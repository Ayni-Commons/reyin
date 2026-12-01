import 'package:flutter/material.dart';

void main() => runApp(const ReyinExampleApp());

class ReyinExampleApp extends StatelessWidget {
  const ReyinExampleApp({super.key});

  @override
  Widget build(BuildContext context) {
    return const MaterialApp(
      home: Scaffold(body: Center(child: Text('Reyin FFI example'))),
    );
  }
}
