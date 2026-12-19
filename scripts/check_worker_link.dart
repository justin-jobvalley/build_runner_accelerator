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
  int checkedLinks = 0;

  @override
  Uint8List putGet(String key, Uint8List bytes) {
    if (key.endsWith('.linked')) {
      links++;
      if (key.startsWith('build-checked-')) checkedLinks++;
    }
    return super.putGet(key, bytes);
  }
}

Future<void> main(List<String> args) async {
  final sdk = File(args.single).readAsBytesSync();
  await checkLinks(sdk, mixed: false);
  await checkLinks(sdk, mixed: true);
  await checkParts(sdk);
}

Future<void> checkLinks(Uint8List sdk, {required bool mixed}) async {
  final store = _Store();
  final files = MemoryResourceProvider();
  final leaf = files.newFile(
    '/leaf.dart',
    'typedef Value = int; class Other {}',
  );
  // The larger consumer reads a fine-grained leaf and re-exports a
  // five-library group that must invalidate via its transitive API key.
  final size = mixed ? 32 : 2;
  final entry = files.newFile('/a.dart', """
import 'leaf.dart';
import 'part1.dart';
${mixed ? "export 'coarse.dart';" : ''}
Value get result => throw 0;
""");
  for (var i = 1; i < size; i++) {
    final next = i + 1 == size ? 'a' : 'part${i + 1}';
    files.newFile('/part$i.dart', "import '$next.dart';");
  }
  if (mixed) {
    files.newFile('/coarse.dart', "import 'c1.dart'; class Old {}");
    for (var i = 1; i <= 4; i++) {
      final next = i == 4 ? 'coarse' : 'c${i + 1}';
      files.newFile('/c$i.dart', "import '$next.dart';");
    }
  }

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
    if (actual != type || store.links - before != links) {
      throw StateError(
        'Expected $type and $links links after $edit, got '
        '$actual, ${store.links - before} links',
      );
    }
  }

  await check('int', mixed ? 3 : 2);
  if (mixed && store.checkedLinks != 1) {
    throw StateError('Expected a consumer with mixed dependencies');
  }
  await check('int', 1, 'typedef Value = int; class Other { int? field; }');
  await check('String', 2, 'typedef Value = String; class Other {}');
  driver = start();
  await check('String', 0);
  await check('int', 2, 'typedef Value = int; class Other {}');
  if (mixed) {
    const path = '/coarse.dart';
    files
        .getFile(path)
        .writeAsStringSync(
          "import 'c1.dart'; class New {} typedef Remote = String;",
        );
    driver.changeFile(path);
    await driver.applyPendingFileChanges();
    await check('int', 2);
    final result =
        await driver.currentSession.getLibraryByUri(entry.toUri().toString())
            as LibraryElementResult;
    final exports = result.element.exportNamespace.definedNames2;
    if (!exports.containsKey('New') || exports.containsKey('Old')) {
      throw StateError('Stale export after a coarse dependency changed');
    }

    // Move the coarse type behind the leaf. The consumer must see a
    // change even though its direct import's source stays identical.
    entry.writeAsStringSync(
      entry.readAsStringSync().replaceFirst("export 'coarse.dart';", ''),
    );
    driver.changeFile(entry.path);
    await check('String', 2, """
import 'coarse.dart';
export 'dart:async' show Future;
typedef Value = Remote;
class Other extends New {}
""");
    files
        .getFile(path)
        .writeAsStringSync(
          "import 'c1.dart'; class New {} typedef Remote = double;",
        );
    driver.changeFile(path);
    await driver.applyPendingFileChanges();
    await check('double', 3);
    driver = start();
    await check('double', 0);
  }
}

// A result may outlive its analysis session. Reading a part for the first
// time after a driver refresh must still parse the original file contents.
Future<void> checkParts(Uint8List sdk) async {
  final files = MemoryResourceProvider();
  final entry = files.newFile('/model.dart', """
part 'a.dart';
part 'b.dart';
part 'c.dart';
""");
  final part = files.newFile('/a.dart', "part of 'model.dart'; class Old {}");
  files.newFile('/b.dart', "part of 'model.dart'; class Second {}");
  files.newFile('/c.dart', "part of 'model.dart'; class Broken {");
  final driver = createAnalysisDriver(
    resourceProvider: files,
    sdkSummaryBytes: sdk,
    analysisOptions: AnalysisOptionsBuilder().build(),
    uriResolvers: [ResourceUriResolver(files)],
    packages: Packages({}),
    byteStore: _Store(),
  );
  Future<ParsedLibraryResult> parse() async {
    final session = driver.currentSession;
    final library =
        await session.getLibraryByUri(entry.toUri().toString())
            as LibraryElementResult;
    return session.getParsedLibraryByElement(library.element)
        as ParsedLibraryResult;
  }

  final first = await parse();
  final second = await parse();
  ParsedUnitResult unit(ParsedLibraryResult library, String path) =>
      library.units.singleWhere((unit) => unit.path == path);
  final before = unit(first, part.path);
  final sibling = unit(second, part.path);
  part.writeAsStringSync("part of 'model.dart'; class New {}");
  driver.changeFile(part.path);
  await driver.applyPendingFileChanges();
  final fresh = unit(await parse(), part.path);
  final broken = unit(first, '/c.dart');
  if (identical(before.unit, sibling.unit) ||
      !identical(before.unit, before.unit) ||
      !before.unit.toSource().contains('class Old') ||
      !fresh.unit.toSource().contains('class New') ||
      broken.diagnostics.isEmpty ||
      !identical(broken.diagnostics, broken.diagnostics)) {
    throw StateError('Part snapshot, AST ownership or diagnostics changed');
  }
}
