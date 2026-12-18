import 'dart:convert';
import 'dart:io';

import 'package:build_runner_accelerator/src/sdk_summary_cache.dart';
import 'package:package_config/package_config.dart';
import 'package:path/path.dart' as p;
import 'package:test/test.dart';

void main() {
  late Directory root;
  late Directory sdk;
  late Directory checkout;
  late File revision;
  late File engine;
  late File embedder;
  late File summary;
  late File deps;
  late String cache;
  late PackageConfig packages;
  late String stamp;

  void fresh() {
    checkout = root.createTempSync('checkout');
    summary = File(p.join(checkout.path, 'sdk.sum'));
    deps = File('${summary.path}.deps');
  }

  setUp(() {
    root = Directory.systemTemp.createTempSync('sdk-cache-');
    cache = p.join(root.path, 'cache');
    sdk = Directory(p.join(root.path, 'sdk'));
    Directory(p.join(sdk.path, 'lib')).createSync(recursive: true);
    revision = File(p.join(sdk.path, 'revision'))..writeAsStringSync('sdk-a');
    engine = File(p.join(root.path, 'engine.stamp'))..writeAsStringSync('a');
    embedder =
        File(p.join(root.path, 'pkg', 'sky_engine', 'lib', '_embedder.yaml'))
          ..createSync(recursive: true)
          ..writeAsStringSync('embedder');
    final names = ['analyzer', 'build_runner'];
    packages = PackageConfig([
      for (final name in names)
        Package(
          name,
          root.uri.resolve('$name/'),
          packageUriRoot: Uri.parse('lib/'),
        ),
    ]);
    stamp = jsonEncode({
      'sdk': Platform.version,
      for (final name in names) name: p.join(root.path, name),
    });
    fresh();
  });
  tearDown(() => root.deleteSync(recursive: true));

  Future<String> run({bool hit = false, bool flutter = false}) {
    return seedSdkSummary(
      packages,
      () async {
        // This callback stands in for stock validation, even on cache hits.
        expect(summary.existsSync(), hit);
        if (hit) {
          expect(summary.readAsBytesSync(), [1, 2, 3]);
          expect(deps.readAsStringSync(), stamp);
        } else {
          summary.writeAsBytesSync([1, 2, 3]);
          deps.writeAsStringSync(stamp);
        }
        return summary.path;
      },
      directory: checkout,
      sdk: sdk,
      flutter: flutter,
      cacheRoot: cache,
    );
  }

  test('a fresh checkout restores a matching pair before validation', () async {
    await run();
    fresh();
    expect(await run(hit: true), summary.path);
    revision.writeAsStringSync('sdk-b');
    fresh();
    await run();
    fresh();
    await run(flutter: true);
    fresh();
    await run(hit: true, flutter: true);
    engine.writeAsStringSync('b');
    fresh();
    await run(flutter: true);
    embedder.writeAsStringSync('new embedder');
    fresh();
    await run(flutter: true);
  });

  test('a different analyzer resolution cannot reuse a summary', () async {
    await run();
    fresh();
    packages = PackageConfig([
      Package(
        'analyzer',
        root.uri.resolve('other/'),
        packageUriRoot: Uri.parse('lib/'),
      ),
      packages['build_runner']!,
    ]);
    await run();
  });

  test('leaves local state alone and propagates generator errors', () async {
    await run();
    fresh();
    deps.writeAsStringSync('stale');
    await expectLater(
      seedSdkSummary(
        packages,
        () async {
          expect(deps.readAsStringSync(), 'stale');
          expect(summary.existsSync(), isFalse);
          throw StateError('failed');
        },
        directory: checkout,
        sdk: sdk,
        flutter: false,
        cacheRoot: cache,
      ),
      throwsStateError,
    );
  });

  test('unknown dependency formats and corrupt records are misses', () async {
    final original = stamp;
    stamp = '{}';
    await run();
    stamp = original;
    fresh();
    await run();
    final data = Directory(cache)
        .listSync(recursive: true)
        .whereType<File>()
        .singleWhere((f) => p.basename(f.path) == 'data');
    data.writeAsBytesSync([0]);
    fresh();
    await run();
  });

  test('a missing revision or an unavailable cache falls back', () async {
    File(cache).writeAsStringSync('blocked');
    await run();
    fresh();
    revision.deleteSync();
    await run();
  });
}
