import 'package:test/test.dart';
import 'package:my_app/calculator.dart';

void main() {
  test('adds up to an even number', () {
    expect(hasEvenSum(2, 4), true);
    expect(hasEvenSum(2, 3), false);
  });
}
