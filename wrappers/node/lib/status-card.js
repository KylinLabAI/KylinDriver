// The `StorageStatusCard` inline persistent indicator (ui_design §4.6) as
// headless text.
//
// All copy lives here, so the §4.6 wording is testable without a UI host and
// identical across toolkits; the host renders the strings it gets. The card
// never reports the user's data as lost (§4.6 wording rule): every failure line
// names an action the app can still take.
//
// The Node binding stops at strings and lines on purpose — a DOM `<div>`, a
// React component or a terminal row each build the same three lines from
// `statusCardText` and `statusDetailLines`, and only the toolkit differs.

'use strict';

const { StorageUiStatus } = require('./status');

/** The three strings one card state renders: glyph, headline, subtitle. */
function statusCardText(snapshot) {
    let glyph;
    let headline;
    switch (snapshot.status) {
        case StorageUiStatus.IDLE:
            glyph = '✓';
            headline = 'All caught up';
            break;
        case StorageUiStatus.SYNCING:
            glyph = '⇄';
            headline = 'Syncing…';
            break;
        case StorageUiStatus.PROBLEM:
            glyph = '⚠';
            headline = 'Problem syncing';
            break;
        case StorageUiStatus.SIGN_IN_NEEDED:
            glyph = '🔑';
            headline = 'Sign-in needed';
            break;
        default:
            // An unknown state still renders something, per §4.6.
            glyph = '⚠';
            headline = 'Problem syncing';
    }

    let subtitle;
    switch (snapshot.status) {
        case StorageUiStatus.IDLE:
            subtitle = snapshot.targetName ? `Saved to ${snapshot.targetName}` : 'Saved';
            break;
        case StorageUiStatus.SYNCING:
            // A pass announces itself before it knows how much is queued, so a
            // zero count must not read "0 items waiting".
            if (snapshot.pending === 0) {
                subtitle = 'Checking for changes…';
            } else {
                const noun = snapshot.pending === 1 ? 'item' : 'items';
                subtitle = `${snapshot.pending} ${noun} waiting`;
            }
            break;
        case StorageUiStatus.PROBLEM:
            subtitle = snapshot.detail || "Couldn't reach the drive.";
            break;
        case StorageUiStatus.SIGN_IN_NEEDED:
            subtitle = snapshot.detail || 'Please sign in again.';
            break;
        default:
            subtitle = snapshot.detail || "Something went wrong. We'll try again.";
    }

    return { glyph, headline, subtitle };
}

/** `HH:mm:ss` in the host's local time zone, for the expanded row. */
function formatSyncTime(epochMillis) {
    const date = new Date(epochMillis);
    const pad = (value) => String(value).padStart(2, '0');
    return `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

/** The privacy-lock glyph, shown beside the headline when the vault is on (§4.5). */
function lockGlyph(snapshot) {
    return snapshot.vaultOn ? '🔒' : null;
}

/**
 * The lines of the expandable detail row (§4.6): target, pending count, last
 * sync, the plain-language error and — last, and only there — the core's own
 * technical message.
 */
function statusDetailLines(snapshot) {
    const lines = [];
    if (snapshot.targetName) {
        lines.push(`Target: ${snapshot.targetName}`);
    }
    lines.push(`Pending: ${snapshot.pending}`);
    if (snapshot.lastSyncTimeMs !== null && snapshot.lastSyncTimeMs !== undefined) {
        lines.push(`Last sync: ${formatSyncTime(snapshot.lastSyncTimeMs)}`);
    }
    if (snapshot.detail) {
        lines.push(snapshot.detail);
    }
    // The core's message is technical, so it stays below the plain line instead
    // of becoming the subtitle.
    if (snapshot.diagnostic) {
        lines.push(snapshot.diagnostic);
    }
    return lines;
}

module.exports = { statusCardText, formatSyncTime, statusDetailLines, lockGlyph };
