import 'package:flutter/widgets.dart';
import 'package:flutter_runner_benchmark/header.dart';
import 'package:flutter_test/flutter_test.dart';

const revision = 'a';

void main() {
  testWidgets('header suite=$revision library=$header', (tester) async {
    await tester.pumpWidget(const Directionality(
      textDirection: TextDirection.ltr,
      child: Text(header),
    ));
    expect(find.text(header), findsOneWidget);
  });
}
