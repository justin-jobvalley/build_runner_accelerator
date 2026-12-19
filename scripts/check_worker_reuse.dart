// Run with dart --packages=<worker-reuse-package_config.json> from the
// application fixture, after compiling with experimental isolation "reuse".
import 'dart:async';
import 'dart:io';

import 'package:analyzer/dart/analysis/analysis_context_collection.dart';
import 'package:analyzer/dart/analysis/results.dart';
import 'package:analyzer/dart/element/element.dart';
// The probe runs against the consumer's compiler resolution.
// ignore: depend_on_referenced_packages
import 'package:dart_style/dart_style.dart';

void check(bool valid, String message) {
  if (!valid) throw StateError(message);
}

Future<void> main() async {
  final dir = Directory.systemTemp.createTempSync('worker-reuse-');
  try {
    await checkImportScopes(dir);
    final file = File.fromUri(dir.uri.resolve('input.dart'))
      ..writeAsStringSync('class Before {}');
    final collection = AnalysisContextCollection(includedPaths: [file.path]);
    try {
      final context = collection.contextFor(file.path);
      final session = context.currentSession;
      final library =
          await session.getLibraryByUri(file.uri.toString())
              as LibraryElementResult;
      SomeParsedLibraryResult parse() =>
          session.getParsedLibraryByElement(library.element);
      final first = runZoned(() {
        final parsed = parse();
        check(parsed is ParsedLibraryResult, 'missing parsed library');
        check(identical(parsed, parse()), 'miss in the same builder zone');
        check(!identical(parsed, runZoned(parse)), 'nested builder shared AST');
        return parsed;
      });
      check(!identical(first, runZoned(parse)), 'next builder shared AST');
      file.writeAsStringSync('class After {}');
      context.changeFile(file.path);
      await context.applyPendingFileChanges();
      final next = context.currentSession;
      final edited =
          await next.getLibraryByUri(file.uri.toString())
              as LibraryElementResult;
      final result =
          next.getParsedLibraryByElement(edited.element) as ParsedLibraryResult;
      check(result.units.single.content == 'class After {}', 'stale AST');
    } finally {
      await collection.dispose();
    }
  } finally {
    dir.deleteSync(recursive: true);
  }

  final version = DartFormatter.latestLanguageVersion;
  final formatter = DartFormatter(languageVersion: version);
  const input = 'void main(){print(42);}';
  final formatted = formatter.format(input);
  check(identical(formatter.format(input), formatted), 'format cache miss');
  check(
    formatter.format(input, uri: 'probe.dart') == formatted,
    'URI changed output',
  );
  final indented = DartFormatter(languageVersion: version, indent: 2);
  check(indented.format(input) != formatted, 'ignored explicit indentation');
  check(formatter.format('void main(){print(43);}') != formatted, 'stale text');
  for (var i = 0; i < 520; i++) {
    formatter.format('const value = $i;');
  }
  check(formatter.format(input) == formatted, 'eviction changed output');
}

// Link a cycle large enough to share indexes. Exercise lookups through two
// libraries and a filtered prefix, then replace a declaration in the exporter.
Future<void> checkImportScopes(Directory dir) async {
  File source(String name) => File.fromUri(dir.uri.resolve('$name.dart'));
  final wide = source('wide');
  wide.writeAsStringSync('''
${List.generate(40, (i) => 'class Export$i {}').join('\n')}
class Collision {}
class Before {}
int value = 0;
extension Marker on String { int get marker => length; }
''');
  source('other').writeAsStringSync('class Collision {} class Hidden {}');
  for (var i = 0; i < 16; i++) {
    source('cycle$i').writeAsStringSync('''
import 'cycle${(i + 1) % 16}.dart';
import 'wide.dart';
import 'other.dart' show Collision;
import 'wide.dart' as p;
import 'other.dart' as p hide Collision;
class Member$i extends Export$i {
  Member${(i + 1) % 16}? next;
  p.Export0? item;
}
''');
  }
  final root = source('cycle0');
  final collection = AnalysisContextCollection(includedPaths: [dir.path]);
  try {
    final context = collection.contextFor(root.path);
    for (final edited in [false, true]) {
      if (edited) {
        wide.writeAsStringSync(
          wide.readAsStringSync().replaceFirst('class Before', 'class After'),
        );
        context.changeFile(wide.path);
        await context.applyPendingFileChanges();
      }
      for (final i in [0, 15]) {
        final result =
            await context.currentSession.getLibraryByUri(
                  source('cycle$i').uri.toString(),
                )
                as LibraryElementResult;
        final fragment = result.element.firstFragment;
        final scope = fragment.scope;
        check(
          result.element.classes.single.supertype?.element.name == 'Export$i',
          'wrong linked superclass',
        );
        final value = scope.lookup('value');
        check(value.getter != null && value.setter != null, 'lost accessor');
        check(scope.lookup('Hidden').getter == null, 'ignored show');
        final conflict = scope.lookup('Collision').getter;
        check(
          conflict is MultiplyDefinedElement &&
              conflict.conflictingElements.length == 2,
          'lost conflict',
        );
        check(
          identical(conflict, scope.lookup('Collision').getter),
          'unstable conflict',
        );
        final prefix = fragment.prefixes.single.scope;
        check(
          prefix.lookup('Collision').getter is ClassElement,
          'ignored hide',
        );
        check(
          prefix.lookup('Hidden').getter != null,
          'lost prefixed declaration',
        );
        check(
          fragment.accessibleExtensions
                  .where((e) => e.name == 'Marker')
                  .length ==
              1,
          'lost or duplicated extension',
        );
        check(
          (scope.lookup('After').getter != null) == edited &&
              (scope.lookup('Before').getter == null) == edited,
          'stale import',
        );
      }
    }
  } finally {
    await collection.dispose();
  }
}
