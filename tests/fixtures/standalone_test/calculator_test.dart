import 'package:test/test.dart';
import 'package:my_app/calculator.dart';

void main() {
  test('adds two numbers', () {
    final result = add(2, 3);
    expect(result, 5);
  });
}
