import 'dart:collection';
import 'dart:typed_data';

import 'package:build/build.dart';
// ignore: implementation_imports
import 'package:build_runner/src/build/asset_content.dart' show AssetContent;
import 'package:crypto/crypto.dart';

import 'blake3.dart';

/// Owned, immutable bytes and their lazily computed content-only BLAKE3.
/// Public builder reads receive copies; neither input buffers nor callers can
/// mutate the bytes after the digest has been computed.
final class AssetReadContent {
  AssetReadContent(List<int> bytes)
    : bytes = Uint8List.fromList(bytes).asUnmodifiableView();

  /// Wraps an already-owned, unshared [Uint8List] without copying it again.
  ///
  /// Callers must transfer exclusive ownership of [bytes] and its backing
  /// buffer so neither callers nor future reads can mutate the cached snapshot.
  AssetReadContent.owned(Uint8List bytes) : bytes = bytes.asUnmodifiableView();

  final Uint8List bytes;
  // Private to resolver loads. Builder-facing byte reads still receive copies.
  AssetContent? _analyzerContent;
  AssetContent get analyzerContent =>
      _analyzerContent ??= AssetContent.bytes(bytes);
  // Only a successful lossless UTF-8 round trip can supply the digest
  // of the decoded string. A leading BOM disappears during decoding.
  String? digestOfAnalyzerText(String text) {
    final content = _analyzerContent;
    if (content == null ||
        text.isEmpty ||
        (bytes.length >= 3 &&
            bytes[0] == 0xef &&
            bytes[1] == 0xbb &&
            bytes[2] == 0xbf)) {
      return null;
    }
    try {
      // build_runner 2.15 can decode a fresh String on every call.
      // Compare the full value even when the decoder does not memoize it.
      return content.stringValue() == text ? contentDigest : null;
    } on FormatException {
      return null;
    }
  }

  String? _digest;

  String? get cachedContentDigest => _digest;

  String get contentDigest => _digest ??= blake3Hex(bytes);

  /// Uncached build_runner-compatible MD5 of content followed by asset ID.
  Digest digestFor(AssetId id) {
    final result = _DigestSink();
    md5.startChunkedConversion(result)
      ..add(bytes)
      // Preserve codeUnits: UTF-8 would change the existing digest input.
      ..add(id.toString().codeUnits)
      ..close();
    return result.value;
  }
}

final class _DigestSink implements Sink<Digest> {
  late Digest value;

  @override
  void add(Digest data) => value = data;

  @override
  void close() {}
}

/// Replacing/removing/clearing bytes also replaces/removes their digest.
/// Existing worker build/reset invalidation therefore governs both together.
final class AssetReadCache extends MapBase<AssetId, List<int>> {
  AssetReadCache([Map<AssetId, List<int>> initial = const {}]) {
    addAll(initial);
  }

  final _contents = <AssetId, AssetReadContent>{};

  // Candidates are invisible to Map lookups. Keep at most one generation
  // of resolver inputs, bounded by raw bytes and count per resident worker.
  final _previous = <AssetId, AssetReadContent>{};
  bool _snapshotReady = false;

  Iterable<AssetId> get previousAssets =>
      _snapshotReady ? _previous.keys : const <AssetId>[];

  void beginWatchBuild() {
    _snapshotReady = false;
    // A package can finish without ever using the resolver.
    if (!_contents.values.any((entry) => entry._analyzerContent != null)) {
      _contents.clear();
      return;
    }
    _previous.clear();
    var bytes = 0;
    for (final entry in _contents.entries) {
      if (entry.value._analyzerContent == null) continue;
      bytes += entry.value.bytes.length;
      if (bytes > 80 * 1024 * 1024 || _previous.length >= 8192) break;
      _previous[entry.key] = entry.value;
    }
    _contents.clear();
  }

  // Single builds and batches without an explicit delta cannot establish
  // freshness of the connection's asset-digest map after reset.
  void markSnapshotReady() => _snapshotReady = true;

  AssetReadContent? reuse(AssetId id, String expected) {
    if (!_snapshotReady) return null;
    final prior = _previous.remove(id);
    // Compute BLAKE3 from the owned bytes themselves, never from an old
    // frontend hint. A concurrently edited file can differ from its hint.
    if (prior == null || prior.contentDigest != expected) return null;
    return _contents[id] = prior;
  }

  AssetReadContent? contentFor(AssetId id) => _contents[id];

  /// Stores an exclusively owned [Uint8List] without an extra defensive copy.
  AssetReadContent putOwned(AssetId key, Uint8List value) {
    final content = AssetReadContent.owned(value);
    _previous.remove(key);
    _contents[key] = content;
    return content;
  }

  @override
  List<int>? operator [](Object? key) => _contents[key]?.bytes;

  @override
  void operator []=(AssetId key, List<int> value) {
    _previous.remove(key);
    _contents[key] = AssetReadContent(value);
  }

  @override
  Iterable<AssetId> get keys => _contents.keys;

  @override
  bool containsKey(Object? key) => _contents.containsKey(key);

  @override
  List<int>? remove(Object? key) {
    _previous.remove(key);
    return _contents.remove(key)?.bytes;
  }

  @override
  void clear() {
    _snapshotReady = false;
    _contents.clear();
    _previous.clear();
  }
}
