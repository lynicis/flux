import 'package:flutter_test/flutter_test.dart';

void main() {
  test('duplicate', () => expect(1 + 1, 2));
  test('duplicate', () => expect(2 + 1, 3));
  test('not executed', () => fail('skip ignored'), skip: true);
}
