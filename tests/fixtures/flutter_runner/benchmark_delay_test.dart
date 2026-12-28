import 'package:flutter_test/flutter_test.dart';

void main() {
  testWidgets('real asynchronous work', (tester) async {
    final result = await tester.runAsync(() async {
      await Future<void>.delayed(const Duration(milliseconds: 100));
      return true;
    });
    expect(result, isTrue);
  });
}
