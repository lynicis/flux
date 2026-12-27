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
  final socket = await WebSocket.connect(
    'ws://127.0.0.1:$port/$token',
    compression: CompressionOptions.compressionOff,
  );
  final filters = Platform.environment['FLUX_TEST_FILTERS'];
  bool Function(String)? matches;
  if (filters != null) {
    try {
      final values = jsonDecode(filters) as List;
      final patterns = (values[0] as List)
          .cast<String>()
          .map((pattern) => RegExp(pattern))
          .toList();
      final literals = (values[1] as List).cast<String>();
      matches = (name) =>
          patterns.every((pattern) => name.contains(pattern)) &&
          literals.every((literal) => name.contains(literal));
    } on FormatException catch (error) {
      socket.add(
        jsonEncode([
          0,
          {
            'type': 'loadException',
            'message': 'Invalid test name regex: ${error.message}',
          },
        ]),
      );
      await socket.close();
      return;
    }
  }
  final errors = ReceivePort();
  final channel = RemoteListener.start(() {
    Isolate.current.setErrorsFatal(false);
    Isolate.current.addErrorListener(errors.sendPort);
    errors.listen((dynamic pair) {
      Zone.current.handleUncaughtError(
        IsolateSpawnException(pair[0] as String),
        Trace.parse(pair[1] as String? ?? ''),
      );
    });
    return runSuite;
  });
  socket.map((message) => jsonDecode(message as String)).pipe(channel.sink);
  try {
    final selected = matches;
    final events = selected == null
        ? channel.stream
        : channel.stream.map((event) => selectCases(event, selected));
    await socket.addStream(events.map(jsonEncode));
  } finally {
    errors.close();
    await socket.close();
  }
}

// RemoteListener supplies full case names. Use Dart's own RegExp semantics and
// remove empty branches before the host can schedule their group hooks.
dynamic selectCases(dynamic event, bool Function(String) matches) {
  if (event is List && event.length == 2 && event[0] == 0) {
    final message = event[1];
    if (message is Map && message['type'] == 'success') {
      filterGroup(message['root'] as Map, matches);
    }
  }
  return event;
}

bool filterGroup(Map group, bool Function(String) matches) {
  final entries = group['entries'] as List;
  entries.retainWhere(
    (entry) => entry['type'] == 'group'
        ? filterGroup(entry as Map, matches)
        : matches(entry['name'] as String),
  );
  return entries.isNotEmpty;
}
