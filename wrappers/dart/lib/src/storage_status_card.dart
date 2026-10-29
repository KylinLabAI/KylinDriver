// The StorageStatusCard inline persistent indicator (ui_design.md §4.6). It
// renders the four states — caught up / syncing (with pending count) /
// problem (with a Try again affordance) / sign-in needed — plus the lock
// glyph when the privacy lock is on, and an expandable detail row. It never
// reports the user's data as lost (§4.6 wording rule).

import 'package:flutter/material.dart';

import 'status.dart';

/// A compact status card bound to a [StorageStatusController].
class StorageStatusCard extends StatelessWidget {
  const StorageStatusCard({super.key, required this.controller});

  final StorageStatusController controller;

  @override
  Widget build(BuildContext context) {
    return AnimatedBuilder(
      animation: controller,
      builder: (context, _) => _build(context, controller.snapshot),
    );
  }

  Widget _build(BuildContext context, StorageSnapshot s) {
    final (glyph, headline) = switch (s.status) {
      StorageUiStatus.idle => ('✓', 'All caught up'),
      StorageUiStatus.syncing => ('⇄', 'Syncing…'),
      StorageUiStatus.problem => ('⚠', 'Problem syncing'),
      StorageUiStatus.signInNeeded => ('🔑', 'Sign-in needed'),
    };

    final subtitle = switch (s.status) {
      StorageUiStatus.idle =>
        s.targetName == null ? 'Saved' : 'Saved to ${s.targetName}',
      // A pass announces itself before it knows how much is queued, so a zero
      // count must not read as "0 items waiting".
      StorageUiStatus.syncing => s.pending == 0
          ? 'Checking for changes…'
          : '${s.pending} ${s.pending == 1 ? 'item' : 'items'} waiting',
      StorageUiStatus.problem => s.detail ?? "Couldn't reach the drive.",
      StorageUiStatus.signInNeeded => s.detail ?? 'Please sign in again.',
    };

    return ExpansionTile(
      tilePadding: const EdgeInsets.symmetric(horizontal: 12),
      leading: Text(glyph, style: const TextStyle(fontSize: 20)),
      title: Row(
        children: [
          Flexible(child: Text(headline, key: const ValueKey('status-headline'))),
          if (s.vaultOn) ...[
            const SizedBox(width: 6),
            const Icon(Icons.lock, size: 14, key: ValueKey('lock-glyph')),
          ],
        ],
      ),
      subtitle: Text(subtitle, key: const ValueKey('status-subtitle')),
      // "Try again" runs a sync pass; "Sign in" starts the sign-in flow. They
      // are separate actions — a retry cannot fix an expired token (§4.6).
      trailing: switch (s.status) {
        StorageUiStatus.problem => TextButton(
            key: const ValueKey('try-again'),
            onPressed: controller.onRetry == null ? null : controller.retry,
            child: const Text('Try again'),
          ),
        StorageUiStatus.signInNeeded => TextButton(
            key: const ValueKey('sign-in'),
            onPressed: controller.onSignIn,
            child: const Text('Sign in'),
          ),
        _ => null,
      },
      children: [
        Padding(
          padding: const EdgeInsets.fromLTRB(12, 0, 12, 12),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              if (s.targetName != null) Text('Target: ${s.targetName}'),
              Text('Pending: ${s.pending}'),
              if (s.lastSyncTime != null)
                Text('Last sync: ${_formatTime(s.lastSyncTime!)}'),
              if (s.detail != null) Text(s.detail!),
              // The core's own message is technical, so it stays below the
              // plain line (§4.6) instead of becoming the subtitle.
              if (s.diagnostic != null)
                Text(
                  s.diagnostic!,
                  key: const ValueKey('status-diagnostic'),
                  style: Theme.of(context).textTheme.bodySmall,
                ),
            ],
          ),
        ),
      ],
    );
  }

  String _formatTime(DateTime t) {
    final local = t.toLocal();
    String two(int n) => n.toString().padLeft(2, '0');
    return '${two(local.hour)}:${two(local.minute)}:${two(local.second)}';
  }
}
