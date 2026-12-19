// Run with dart --packages=<worker-link-package_config.json>
// scripts/check_worker_link.dart <path to build_resolvers/sdk.sum>.
import 'dart:io';
import 'dart:typed_data';

import 'package:analyzer/dart/analysis/results.dart';
import 'package:analyzer/file_system/memory_file_system.dart';
import 'package:analyzer/src/clients/build_resolvers/build_resolvers.dart';
import 'package:analyzer/src/dart/analysis/byte_store.dart'
    show MemoryByteStore;
import 'package:analyzer/src/file_system/file_system.dart';

class _Store extends MemoryByteStore {
  int links = 0;
  int sdkWrites = 0;

  @override
  Uint8List putGet(String key, Uint8List bytes) {
    if (key.endsWith('.linked')) links++;
    if (key.startsWith('build-sdk-')) sdkWrites++;
    return super.putGet(key, bytes);
  }
}

Future<void> main(List<String> args) async {
  final sdk = File(args.single).readAsBytesSync();
  final store = _Store();
  final files = MemoryResourceProvider();
  final leaf = files.newFile(
    '/leaf.dart',
    'typedef Value = int; class Other {}',
  );
  final entry = files.newFile('/a.dart', """
import 'leaf.dart';
import 'b.dart';
Value get result => throw 0;
""");
  files.newFile('/b.dart', "import 'a.dart'; class B {}");

  AnalysisDriverForPackageBuild start() => createAnalysisDriver(
    resourceProvider: files,
    sdkSummaryBytes: sdk,
    analysisOptions: AnalysisOptionsBuilder().build(),
    uriResolvers: [ResourceUriResolver(files)],
    packages: Packages({}),
    byteStore: store,
  );
  var driver = start();
  Future<void> check(String type, int links, [String? edit]) async {
    final before = store.links;
    if (edit != null) {
      leaf.writeAsStringSync(edit);
      driver.changeFile(leaf.path);
      await driver.applyPendingFileChanges();
    }
    final result =
        await driver.currentSession.getLibraryByUri(entry.toUri().toString())
            as LibraryElementResult;
    final actual = result.element.getters.single.returnType.getDisplayString();
    if (actual != type ||
        store.links - before != links ||
        store.sdkWrites != 1) {
      throw StateError(
        'Expected $type and $links links after $edit, got '
        '$actual, ${store.links - before} links, ${store.sdkWrites} SDK writes',
      );
    }
  }

  await check('int', 2);
  await check('int', 1, 'typedef Value = int; class Other { int? field; }');
  await check('String', 2, 'typedef Value = String; class Other {}');
  driver = start();
  await check('String', 0);
  await check('int', 2, 'typedef Value = int; class Other {}');
}
