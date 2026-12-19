import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:picket_window/main.dart';

void main() {
  testWidgets('picket renders titlebar and items from host state',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(420, 320);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);

    final host = Host();
    host.state.value = <String, dynamic>{
      'type': 'state',
      'fence': <String, dynamic>{
        'id': 1,
        'title': 'Programs',
        'x': 0,
        'y': 0,
        'w': 420,
        'h': 320,
        'rolled_up': false,
        'active_tab': 0,
        'sort': 'Name',
        'list_view': false,
        'icon_size': null,
        'opacity': null,
        'tint': null,
        'locked': false,
        'tabs': <dynamic>[
          <String, dynamic>{'title': 'Programs'},
        ],
      },
      'items': <dynamic>[
        <String, dynamic>{
          'name': 'Alpha.txt',
          'path': r'C:\Users\test\Desktop\Alpha.txt',
          'icon': '',
          'is_dir': false,
        },
        <String, dynamic>{
          'name': 'Games',
          'path': r'C:\Users\test\Desktop\Games',
          'icon': '',
          'is_dir': true,
        },
      ],
      'portal': null,
      'style': <String, dynamic>{
        'opacity': 0.55,
        'tint': <int>[10, 10, 14],
        'titlebar_tint': <int>[5, 5, 8],
        'icon_size': 40,
        'show_titles': true,
        'hide_scrollbars': true,
        'corner_radius': 10,
        'fade_until_mouseover': false,
        'rollup_enabled': true,
        'tabs_enabled': true,
        'tabs_mouseover': false,
        'lock_all': false,
        'snap_enabled': true,
      },
      'visible': true,
      'peek': false,
    };

    await tester.pumpWidget(PicketRoot(mode: 'picket', host: host));
    await tester.pump();

    expect(find.text('Programs'), findsWidgets);
    expect(find.text('Alpha.txt'), findsOneWidget);
    expect(find.text('Games'), findsOneWidget);
    expect(find.byIcon(Icons.menu), findsOneWidget);

    // Hamburger opens the picket menu.
    await tester.tap(find.byIcon(Icons.menu));
    await tester.pumpAndSettle();
    expect(find.text('Rename'), findsOneWidget);
    expect(find.text('Configure'), findsOneWidget);
  });

  testWidgets('settings renders sidebar and About tab',
      (WidgetTester tester) async {
    tester.view.physicalSize = const Size(1000, 800);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);

    final host = Host();
    host.state.value = <String, dynamic>{
      'type': 'state',
      'config': <String, dynamic>{
        'fences': <dynamic>[],
        'rules': <dynamic>[
          <String, dynamic>{
            'kind': 'Folders',
            'fence_title': 'Folders',
            'enabled': true,
          },
        ],
        'opacity': 0.55,
        'tint': <int>[10, 10, 14],
        'titlebar_tint': <int>[5, 5, 8],
        'icon_size': 40,
        'corner_radius': 10,
        'light_theme': false,
        'hidden': false,
        'page': 0,
      },
      'status': '',
      'version': '1.0.0',
      'firstLaunch': false,
      'hasBackup': false,
      'backups': <dynamic>[],
      'update': null,
      'configDir': r'C:\Users\test\AppData\Roaming\Picket',
    };

    await tester.pumpWidget(PicketRoot(mode: 'settings', host: host));
    await tester.pump();

    expect(find.text('Welcome'), findsWidgets);
    expect(find.text('Personalization'), findsOneWidget);
    expect(find.text('Getting started'), findsOneWidget);

    await tester.tap(find.text('About'));
    await tester.pump();
    expect(find.text('Version 1.0.0'), findsOneWidget);
    expect(find.text('Venmo @Shawn-Rodis'), findsOneWidget);
    expect(find.text(r'Cash App $ShawnRodis'), findsOneWidget);
  });
}
