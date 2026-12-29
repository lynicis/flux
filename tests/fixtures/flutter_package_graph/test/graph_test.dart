import 'dart:ffi';

import 'package:flutter/foundation.dart' show FlutterError;
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';

@Native<Int32 Function()>(assetId: 'package:assets_and_hook/greeting.dart')
external int graph_greeting();

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  test('the root dev dependency reaches the package asset', () async {
    const key = 'packages/assets_and_hook/assets/greeting.txt';
    expect(await rootBundle.loadString(key), 'hello from a package asset\n');
  });

  test('the root dev dependency reaches the native build hook', () {
    expect(graph_greeting(), 42);
  });

  test('a transitive dev-only package does not contribute assets', () async {
    const key = 'packages/dev_only/assets/greeting.txt';
    await expectLater(rootBundle.loadString(key), throwsA(isA<FlutterError>()));
  });
}
