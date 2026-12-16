import 'package:flutter_test/flutter_test.dart';
import 'package:reyin/reyin.dart';

import '../example/lib/print_template.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  test('the template example ends on the simulator with two labels', () async {
    final info = await printTemplate();
    expect(info.state, JobState.completed);
    expect(info.labelsConfirmed, 2);
  });
}
