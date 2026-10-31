// The `pickProvider()` storage chooser (ui_design §4.1) as a headless model.
//
// It renders exactly the compiled-in provider rows the core returns — absent
// connectors are simply not listed. The iCloud row uses the honest,
// container-scoped wording required by §3.12; the previously chosen row shows a
// "currently saving here" badge.
//
// Node ships no DOM, so the UI binding is the model plus the copy below: a host
// renders it with `document.createElement`, React, Ink, or a terminal list. The
// README shows both a DOM and a React skin over the same state, and every rule
// lives here so it is testable without a UI host and identical across toolkits.

'use strict';

/**
 * A short, honest description line per provider kind (§4.1). Keys match the
 * core's `KINDS` table (`webdav`, `google_drive`, `onedrive`, `huawei_drive`,
 * `icloud`); an unknown kind yields an empty line rather than a guess.
 */
function providerDescriptor(kind) {
    switch (kind) {
        case 'webdav':
            return 'Synology · QNAP · TrueNAS · Jianguoyun · …';
        case 'google_drive':
            return 'Sign in with your Google account';
        case 'onedrive':
            return 'Sign in with Microsoft';
        case 'huawei_drive':
            return 'Sign in with your HUAWEI ID';
        // §3.12: never imply access to the rest of the user's iCloud Drive.
        case 'icloud':
            return 'No access to the rest of iCloud Drive';
        default:
            return '';
    }
}

/**
 * The user-facing title for a chooser row. The iCloud row is labelled with the
 * honest, container-scoped phrase (§3.12) rather than the core's internal
 * display name ("iCloud Drive (CloudKit container)"), which would imply
 * whole-Drive access.
 */
function providerTitle(row) {
    return row.kind === 'icloud' ? "This app's space in your iCloud" : row.displayName;
}

/** The strings one row renders: title, descriptor, and the two badges. The row's
 * `kind` is carried along because a host selects the row it rendered, and
 * `select()` needs that identity back. */
function providerRowText(row, model) {
    return {
        kind: row.kind,
        title: providerTitle(row),
        descriptor: providerDescriptor(row.kind),
        selected: model.isSelected(row),
        current: model.isCurrent(row),
        enabled: row.available,
        continueLabel: 'Continue',
        cancelLabel: 'Cancel',
        currentBadge: 'currently saving here',
    };
}

/** Selection rules for the chooser. Pure value type — no UI, no native handle. */
class PickProviderModel {
    constructor(rows, currentKind, selectedKind) {
        this.rows = Array.isArray(rows) ? rows.slice() : [];
        this.currentKind = currentKind === undefined ? null : currentKind;
        this.selectedKind = selectedKind === undefined ? null : selectedKind;
    }

    /** The "Continue" button is enabled only once a usable row is picked. */
    get canContinue() {
        return this.selection !== null;
    }

    get selection() {
        if (this.selectedKind === null) {
            return null;
        }
        return this.rows.find((row) => row.kind === this.selectedKind && row.available) || null;
    }

    /**
     * Selects a row. Accepts either a core row or one of the rendered
     * `headText().rows`, because a host naturally hands back the row it drew.
     * Returns `false` for an unavailable row — an absent connector cannot be
     * picked, because connecting could only fail.
     */
    select(row) {
        if (!row || typeof row.kind !== 'string') {
            return false;
        }
        if (row.available !== true && row.enabled !== true) {
            return false;
        }
        this.selectedKind = row.kind;
        return true;
    }

    isSelected(row) {
        return this.selectedKind === row.kind;
    }

    isCurrent(row) {
        return row.kind === this.currentKind;
    }

    /** The heading and intro the panel shows above the rows (§4.1). */
    headText() {
        return {
            headline: 'Choose where your data is saved',
            intro:
                'This app will store its data in the place you pick. You can change it anytime.',
            rows: this.rows.map((row) => providerRowText(row, this)),
        };
    }
}

module.exports = { PickProviderModel, providerDescriptor, providerTitle, providerRowText };
