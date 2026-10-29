// The pickProvider() storage chooser (ui_design.md §4.1). It renders exactly
// the compiled-in provider rows the core returns — absent connectors are
// simply not listed. The iCloud row uses the honest, container-scoped wording
// required by §3.12; the previously chosen row shows a "currently saving here"
// badge.

import 'package:flutter/material.dart';

import 'client.dart';

/// A short, honest description line per provider kind (§4.1). Keys match the
/// core's `KINDS` table (`webdav`, `google_drive`, `onedrive`, `huawei_drive`,
/// `icloud`); an unknown kind yields an empty line rather than a guess.
String providerDescriptor(String kind) => switch (kind) {
      'webdav' => 'Synology · QNAP · TrueNAS · Jianguoyun · …',
      'google_drive' => 'Sign in with your Google account',
      'onedrive' => 'Sign in with Microsoft',
      'huawei_drive' => 'Sign in with your HUAWEI ID',
      // §3.12: never imply access to the rest of the user's iCloud Drive.
      'icloud' => 'No access to the rest of iCloud Drive',
      _ => '',
    };

/// The user-facing title for a chooser row. The iCloud row is labelled with
/// the honest, container-scoped phrase (§3.12) rather than the core's internal
/// display name ("iCloud Drive (CloudKit container)"), which would imply
/// whole-Drive access.
String providerTitle(ProviderRow row) =>
    row.kind == 'icloud' ? "This app's space in your iCloud" : row.displayName;

/// Shows the chooser and returns the picked row, or `null` if cancelled.
///
/// [rows] normally comes from `StorageClient.providers()` (already filtered to
/// the connectors compiled into this build). [currentKind] marks the
/// previously chosen provider with the "currently saving here" badge.
Future<ProviderRow?> pickProvider(
  BuildContext context, {
  required List<ProviderRow> rows,
  String? currentKind,
}) =>
    showDialog<ProviderRow>(
      context: context,
      builder: (_) => PickProviderDialog(rows: rows, currentKind: currentKind),
    );

/// The chooser body as a standalone widget (embed it in a sheet/dialog).
class PickProviderDialog extends StatefulWidget {
  const PickProviderDialog({super.key, required this.rows, this.currentKind});

  final List<ProviderRow> rows;
  final String? currentKind;

  @override
  State<PickProviderDialog> createState() => _PickProviderDialogState();
}

class _PickProviderDialogState extends State<PickProviderDialog> {
  int? _selected;

  @override
  Widget build(BuildContext context) {
    return AlertDialog(
      title: const Text('Choose where your data is saved'),
      content: SizedBox(
        width: 420,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            const Text(
              "This app will store its data in the place you pick. "
              'You can change it anytime.',
            ),
            const SizedBox(height: 12),
            Flexible(
              child: ListView.builder(
                shrinkWrap: true,
                itemCount: widget.rows.length,
                itemBuilder: (context, index) {
                  final row = widget.rows[index];
                  final isCurrent = row.kind == widget.currentKind;
                  final isSelected = _selected == index;
                  return ListTile(
                    enabled: row.available,
                    selected: isSelected,
                    // An unavailable connector stays listed but is not
                    // selectable — picking it could only fail on connect.
                    onTap: row.available
                        ? () => setState(() => _selected = index)
                        : null,
                    leading: Icon(
                      isSelected ? Icons.radio_button_checked : Icons.radio_button_off,
                    ),
                    title: Row(
                      children: [
                        Flexible(child: Text(providerTitle(row))),
                        if (isCurrent) ...[
                          const SizedBox(width: 8),
                          Flexible(
                            child: Text(
                              'currently saving here',
                              key: const ValueKey('current-badge'),
                              style: Theme.of(context).textTheme.bodySmall,
                            ),
                          ),
                        ],
                      ],
                    ),
                    subtitle: Text(
                      providerDescriptor(row.kind),
                      key: ValueKey('descriptor-${row.kind}'),
                    ),
                  );
                },
              ),
            ),
          ],
        ),
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.of(context).pop(null),
          child: const Text('Cancel'),
        ),
        FilledButton(
          key: const ValueKey('continue'),
          onPressed: _selected == null
              ? null
              : () => Navigator.of(context).pop(widget.rows[_selected!]),
          child: const Text('Continue'),
        ),
      ],
    );
  }
}
