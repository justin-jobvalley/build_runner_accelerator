// Run with dart --packages=<worker-reuse-package_config.json> from the
// application fixture, after compiling with experimental isolation "reuse".
import 'dart:async';
import 'dart:io';

import 'package:analyzer/dart/analysis/analysis_context_collection.dart';
import 'package:analyzer/dart/analysis/results.dart';
// The probe runs against the consumer's compiler resolution.
// ignore: depend_on_referenced_packages
import 'package:dart_style/dart_style.dart';

void check(bool valid, String message) {
  if (!valid) throw StateError(message);
}

Future<void> main() async {
  final dir = Directory.systemTemp.createTempSync('worker-reuse-');
  try {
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
