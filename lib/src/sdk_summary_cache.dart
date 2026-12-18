import 'dart:convert';
import 'dart:io';

import 'package:package_config/package_config.dart';
import 'package:path/path.dart' as p;

import 'cache_directory.dart';
import 'indexed_blob_store.dart';

/// Seed a fresh checkout under its existing SDK summary lock. The stock
/// generator always has the final say, including on a shared hit.
Future<String> seedSdkSummary(
  PackageConfig packages,
  Future<String> Function() generate, {
  required Directory directory,
  required Directory sdk,
  required bool flutter,
  String? cacheRoot,
}) async {
  final summary = File(p.join(directory.path, 'sdk.sum'));
  final deps = File('${summary.path}.deps');
  if (summary.existsSync() || deps.existsSync()) return generate();

  // Match build_runner's dependency file exactly. Only publish pairs the
  // stock generator produced with this schema, never an existing local pair.
  final analyzer = packages.resolve(Uri.parse('package:analyzer/'));
  final runner = packages.resolve(Uri.parse('package:build_runner/'));
  if (analyzer?.scheme != 'file' || runner?.scheme != 'file') {
    return generate();
  }
  final dependencies = jsonEncode({
    'sdk': Platform.version,
    'analyzer': p.dirname(p.fromUri(analyzer!)),
    'build_runner': p.dirname(p.fromUri(runner!)),
  });

  final String key;
  try {
    // AOT workers run from a workspace-local SDK facade. Resolve its links
    // so kernel, prewarm and AOT workers see the same SDK installation.
    final lib = Directory(p.join(sdk.path, 'lib')).resolveSymbolicLinksSync();
    final root = p.dirname(lib);
    final revision = File(p.join(root, 'revision')).readAsStringSync().trim();
    if (revision.isEmpty) throw const FormatException('Missing SDK revision');
    final engine = p.join(p.dirname(root), 'engine.stamp');
    key = jsonEncode([
      dependencies,
      lib,
      revision,
      if (flutter) File(engine).readAsStringSync().trim(),
      if (flutter)
        File(
          p.join(sdk.parent.path, 'pkg', 'sky_engine', 'lib', '_embedder.yaml'),
        ).readAsStringSync(),
    ]);
  } on FormatException {
    return generate();
  } on FileSystemException {
    return generate();
  }

  final store = IndexedBlobStore(
    p.join(
      cacheRoot ?? acceleratorCacheDirectory(),
      'byte_store',
      'sdk-summary-v1',
    ),
    maxDataBytes: 64 * 1024 * 1024,
  );
  try {
    final bytes = store.get(key);
    if (bytes != null) {
      try {
        final temp = directory.createTempSync('.summary-');
        try {
          final data = File(p.join(temp.path, 'sdk.sum'))
            ..writeAsBytesSync(bytes);
          final stamp = File('${data.path}.deps')
            ..writeAsStringSync(dependencies);
          data.renameSync(summary.path);
          stamp.renameSync(deps.path);
        } finally {
          temp.deleteSync(recursive: true);
        }
      } on FileSystemException {
        // An incomplete pair is a miss for build_runner.
      }
    }
    final path = await generate();
    if (bytes == null) {
      try {
        if (deps.readAsStringSync() == dependencies) {
          store.put(key, summary.readAsBytesSync());
        }
      } on FileSystemException {
        // Persistence is optional.
      }
    }
    return path;
  } finally {
    store.close();
  }
}
