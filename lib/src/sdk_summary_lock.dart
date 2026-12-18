import 'dart:async';
import 'dart:io';

// ignore: implementation_imports
import 'package:build_runner/src/build/resolver/sdk_summary.dart';
import 'package:package_config/package_config.dart';
import 'package:path/path.dart' as p;

import 'file_lock.dart';
import 'sdk_summary_cache.dart';

/// Outcome of one [sharedSdkSummaryPath] resolution.
class SdkSummaryResult {
  const SdkSummaryResult(
    this.path, {
    required this.lockWaitUs,
    required this.generatorUs,
  });

  final String path;
  final int lockWaitUs;
  final int generatorUs;
}

// POSIX locks are per process, so also serialize calls within this isolate.
final _pending = <String, Future<SdkSummaryResult>>{};

bool isSdkSummaryLockContention(
  FileSystemException error, {
  required String operatingSystem,
}) => isLockContention(error, operatingSystem: operatingSystem);

/// Serialize SDK summary validation and generation across workers and prewarm.
///
/// Always hold the lock while the generator checks its cache: an existing
/// sdk.sum may still need rebuilding after an SDK or dependency change. The OS
/// releases the lock on process exit; lock failures or timeout fall back to
/// the stock generator.
Future<SdkSummaryResult> sharedSdkSummaryPath({
  PackageConfig? packages,
  Future<String> Function() generate = defaultSdkSummaryGenerator,
  Duration lockTimeout = const Duration(minutes: 3),
}) {
  final lockPath = p.absolute(
    '.dart_tool',
    'build_resolvers',
    '.sdk-summary.lock',
  );
  return _pending.putIfAbsent(
    lockPath,
    () => _resolve(lockPath, generate, lockTimeout, packages).whenComplete(() {
      _pending.remove(lockPath);
    }),
  );
}

Future<SdkSummaryResult> _resolve(
  String lockPath,
  Future<String> Function() generate,
  Duration lockTimeout,
  PackageConfig? packages,
) async {
  final stopwatch = Stopwatch()..start();
  RandomAccessFile? handle;
  try {
    // Warm cache validation typically releases the lock in a few ms; retry
    // promptly at first, then back off during cold generation.
    handle = await acquireExclusiveFileLock(
      File(lockPath),
      timeout: lockTimeout,
      retryDelay: (elapsed) => elapsed < const Duration(milliseconds: 100)
          ? const Duration(milliseconds: 5)
          : const Duration(milliseconds: 25),
    );
  } on FileSystemException {
    handle = null;
  }
  final lockWaitUs = stopwatch.elapsedMicroseconds;
  final generatorStopwatch = Stopwatch()..start();
  try {
    final disabled = const {'0', 'false', 'off'}.contains(
      Platform.environment['BUILD_RUNNER_ACCELERATOR_BYTE_STORE']
          ?.toLowerCase(),
    );
    final path = handle == null || packages == null || disabled
        ? await generate()
        : await seedSdkSummary(
            packages,
            generate,
            directory: File(lockPath).parent,
            sdk: File(Platform.resolvedExecutable).parent.parent,
            flutter: isFlutter,
          );
    return SdkSummaryResult(
      path,
      lockWaitUs: lockWaitUs,
      generatorUs: generatorStopwatch.elapsedMicroseconds,
    );
  } finally {
    // Closing the handle releases the lock, without a delete/recreate race.
    await handle?.close();
  }
}
