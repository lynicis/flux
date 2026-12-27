import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:isolate';
import 'package:stack_trace/stack_trace.dart';
import 'package:test_api/backend.dart';

// FLUX_IMPORTS

const packageConfigLocation = FLUX_PACKAGE_CONFIG;

Future<void> main() async {
  final port = Platform.environment['SERVER_PORT'];
  final token = Platform.environment['FLUX_TEST_TOKEN'];
  final socket = await WebSocket.connect('ws://127.0.0.1:$port/$token',
      compression: CompressionOptions.compressionOff);
  final errors = ReceivePort();
  final channel = RemoteListener.start(() {
    Isolate.current.setErrorsFatal(false);
    Isolate.current.addErrorListener(errors.sendPort);
    errors.listen((dynamic pair) {
      Zone.current.handleUncaughtError(IsolateSpawnException(pair[0] as String),
          Trace.parse(pair[1] as String? ?? ''));
    });
    return runSuite;
  });
  socket.map((message) => jsonDecode(message as String)).pipe(channel.sink);
  try {
    await socket.addStream(channel.stream.map(jsonEncode));
  } finally {
    errors.close();
    await socket.close();
  }
}
