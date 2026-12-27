import 'dart:io';

import 'package:code_assets/code_assets.dart';
import 'package:hooks/hooks.dart';

void main(List<String> args) async {
  await build(args, (input, output) async {
    final extension = Platform.isWindows
        ? 'dll'
        : (Platform.isMacOS ? 'dylib' : 'so');
    final library = input.packageRoot.resolve('native.$extension');
    output.dependencies.add(library);
    output.assets.code.add(
      CodeAsset(
        package: input.packageName,
        name: 'greeting.dart',
        file: library,
        linkMode: DynamicLoadingBundled(),
      ),
    );
  });
}
