// Pure mapping and copy tests: no native library, no server, no filesystem.
//
// These pin the golden tables that must be identical across every wrapper — the
// result-code names, the §4.6 wording, the §4.1 chooser rules — so a wording or
// code change fails here even on a machine that has only Node installed.

'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');

const kd = require('../index.js');
const { snapshot } = require('../lib/status');

const { KdCode, KdName, StatusKind, StorageUiStatus } = kd;

test('the code table matches the C macros, in ABI order', () => {
    const expected = [
        [0, 'KD_OK'],
        [1, 'KD_E_INVALID_ARG'],
        [2, 'KD_E_BUFFER_TOO_SMALL'],
        [3, 'KD_E_NOT_FOUND'],
        [4, 'KD_E_PROVIDER_UNAVAILABLE'],
        [5, 'KD_E_AUTH_REQUIRED'],
        [6, 'KD_E_NETWORK'],
        [7, 'KD_E_STALE'],
        [8, 'KD_E_VAULT'],
        [9, 'KD_E_QUEUE_FULL'],
        [10, 'KD_E_STORAGE'],
        [11, 'KD_E_UNSUPPORTED'],
        [12, 'KD_E_INTERNAL'],
    ];
    for (const [value, name] of expected) {
        assert.equal(KdName[value], name);
    }
    assert.equal(Object.keys(KdName).length, expected.length);
    assert.equal(KdCode.AUTH_REQUIRED, 5);
});

test('a code the wrapper does not know keeps its raw value', () => {
    const err = new kd.KylinDriverError(99, 'from a newer core', 'put');
    assert.equal(err.rawCode, 99);
    assert.equal(err.codeName, 'KD_E_UNKNOWN_99');
    assert.match(err.message, /KD_E_UNKNOWN_99 during put: from a newer core/);
    assert.equal(err.coreMessage, 'from a newer core');
});

test('an operation-less error reads like a sentence, not a stub', () => {
    const err = new kd.KylinDriverError(KdCode.NETWORK, 'connection reset');
    assert.equal(err.message, 'KD_E_NETWORK: connection reset');
});

test('every card state maps from the wire kinds it can arrive as', () => {
    const cases = [
        [StatusKind.IDLE, 0, StorageUiStatus.IDLE],
        [StatusKind.SYNCING, 0, StorageUiStatus.SYNCING],
        [StatusKind.PROGRESS, 0, StorageUiStatus.SYNCING],
        [StatusKind.ERROR, KdCode.NETWORK, StorageUiStatus.PROBLEM],
        [StatusKind.AUTH_REQUIRED, KdCode.AUTH_REQUIRED, StorageUiStatus.SIGN_IN_NEEDED],
        // The queue flush reports an auth failure as `error` + KD_E_AUTH_REQUIRED.
        [StatusKind.ERROR, KdCode.AUTH_REQUIRED, StorageUiStatus.SIGN_IN_NEEDED],
        // An unknown future kind folds into PROBLEM rather than disappearing.
        [77, 0, StorageUiStatus.PROBLEM],
    ];
    for (const [rawKind, errorCode, expected] of cases) {
        const event = { rawKind, errorCode, pending: 0, message: '' };
        assert.equal(kd.uiStatusFor(event), expected, `kind ${rawKind} code ${errorCode}`);
    }
});

test('the plain §4.6 line is chosen from the code, and never the core message', () => {
    assert.equal(kd.plainStatusDetail(StatusKind.AUTH_REQUIRED, 0), 'Please sign in again.');
    assert.equal(kd.plainStatusDetail(StatusKind.ERROR, KdCode.NETWORK), "Couldn't reach the drive.");
    assert.equal(
        kd.plainStatusDetail(StatusKind.ERROR, KdCode.STORAGE),
        "Couldn't save on this device.",
    );
    assert.equal(
        kd.plainStatusDetail(StatusKind.ERROR, KdCode.VAULT),
        'Your privacy passphrase is needed.',
    );
    assert.equal(
        kd.plainStatusDetail(StatusKind.ERROR, KdCode.QUEUE_FULL),
        "This device is busy. We'll retry shortly.",
    );
    assert.equal(
        kd.plainStatusDetail(StatusKind.ERROR, KdCode.NETWORK + 500),
        "Something went wrong. We'll try again.",
    );
});

test('the card text is the three strings §4.6 defines, per state', () => {
    const idle = kd.statusCardText(
        snapshot({ status: StorageUiStatus.IDLE, targetName: 'Home NAS' }),
    );
    assert.deepEqual(idle, { glyph: '✓', headline: 'All caught up', subtitle: 'Saved to Home NAS' });

    assert.deepEqual(
        kd.statusCardText(snapshot({ status: StorageUiStatus.IDLE })),
        { glyph: '✓', headline: 'All caught up', subtitle: 'Saved' },
    );

    // A pass announces itself before it knows how much is queued.
    assert.equal(
        kd.statusCardText(snapshot({ status: StorageUiStatus.SYNCING, pending: 0 })).subtitle,
        'Checking for changes…',
    );
    assert.equal(
        kd.statusCardText(snapshot({ status: StorageUiStatus.SYNCING, pending: 1 })).subtitle,
        '1 item waiting',
    );
    assert.equal(
        kd.statusCardText(snapshot({ status: StorageUiStatus.SYNCING, pending: 4 })).subtitle,
        '4 items waiting',
    );

    const problem = kd.statusCardText(
        snapshot({ status: StorageUiStatus.PROBLEM, detail: "Couldn't reach the drive." }),
    );
    assert.equal(problem.glyph, '⚠');
    assert.equal(problem.headline, 'Problem syncing');
    assert.equal(problem.subtitle, "Couldn't reach the drive.");

    const signIn = kd.statusCardText(snapshot({ status: StorageUiStatus.SIGN_IN_NEEDED }));
    assert.equal(signIn.glyph, '🔑');
    assert.equal(signIn.subtitle, 'Please sign in again.');
});

test('a failure line never says the data is lost', () => {
    // §4.6 wording rule: every failure names an action the app can still take.
    // The sentences are taken from the wrapper rather than copied here, so a
    // wording change that says the data was lost fails this test.
    const forbidden = [/lost/i, /deleted/i, /gone/i, /failed permanently/i];
    const cases = [
        [kd.StatusKind.ERROR, kd.KdCode.AUTH_REQUIRED],
        [kd.StatusKind.ERROR, kd.KdCode.NETWORK],
        [kd.StatusKind.ERROR, kd.KdCode.STORAGE],
        [kd.StatusKind.ERROR, kd.KdCode.VAULT],
        [kd.StatusKind.ERROR, kd.KdCode.QUEUE_FULL],
        [kd.StatusKind.ERROR, kd.KdCode.INTERNAL],
        [kd.StatusKind.ERROR, 4242], // an unknown code still maps to a sentence
    ];
    for (const [kind, code] of cases) {
        const line = kd.plainStatusDetail(kind, code);
        assert.equal(typeof line, 'string');
        assert.ok(line.length > 0, `no sentence for code ${code}`);
        for (const pattern of forbidden) {
            assert.doesNotMatch(line, pattern);
        }
    }
});

test('the detail row keeps the core message last', () => {
    const lines = kd.statusDetailLines(
        snapshot({
            status: StorageUiStatus.PROBLEM,
            targetName: 'Home NAS',
            pending: 2,
            lastSyncTimeMs: new Date(2026, 9, 30, 7, 8, 9).getTime(),
            detail: "Couldn't reach the drive.",
            diagnostic: 'dns: no answer',
        }),
    );
    assert.deepEqual(lines, [
        'Target: Home NAS',
        'Pending: 2',
        'Last sync: 07:08:09',
        "Couldn't reach the drive.",
        'dns: no answer',
    ]);
    // An unknown target and no stamp still produce the count line.
    assert.deepEqual(kd.statusDetailLines(snapshot({})), ['Pending: 0']);
});

test('formatSyncTime is local and zero-padded', () => {
    assert.equal(kd.formatSyncTime(new Date(2026, 9, 30, 9, 5, 0).getTime()), '09:05:00');
});

test('the lock glyph follows the vault flag only', () => {
    assert.equal(kd.lockGlyph(snapshot({ vaultOn: true })), '🔒');
    assert.equal(kd.lockGlyph(snapshot({})), null);
});

test('the chooser lists only what the core compiled in, and only picks usable rows', () => {
    const rows = [
        { kind: 'webdav', label: 'webdav', displayName: 'WebDAV / NAS', available: true },
        { kind: 'google_drive', label: 'g', displayName: 'Google Drive', available: true },
        { kind: 'icloud', label: 'i', displayName: 'iCloud Drive (CloudKit container)', available: false },
    ];
    const model = new kd.PickProviderModel(rows, 'webdav');
    assert.equal(model.canContinue, false);
    assert.equal(model.select(rows[0]), true);
    assert.equal(model.canContinue, true);
    assert.equal(model.selection.kind, 'webdav');
    assert.equal(model.isSelected(rows[1]), false);
    assert.equal(model.isCurrent(rows[0]), true);
    // An absent connector cannot be picked: connecting could only fail.
    assert.equal(model.select(rows[2]), false);
    assert.equal(model.selectedKind, 'webdav');
});

test('the iCloud row uses the container-scoped wording (§3.12)', () => {
    const row = { kind: 'icloud', displayName: 'iCloud Drive (CloudKit container)', available: true };
    assert.equal(
        kd.providerTitle(row),
        "This app's space in your iCloud",
    );
    assert.doesNotMatch(kd.providerTitle(row), /CloudKit/);
    assert.equal(kd.providerDescriptor('icloud'), 'No access to the rest of iCloud Drive');
    assert.equal(kd.providerDescriptor('webdav'), 'Synology · QNAP · TrueNAS · Jianguoyun · …');
    assert.equal(kd.providerDescriptor('google_drive'), 'Sign in with your Google account');
    assert.equal(kd.providerDescriptor('onedrive'), 'Sign in with Microsoft');
    assert.equal(kd.providerDescriptor('huawei_drive'), 'Sign in with your HUAWEI ID');
    // An unknown kind gets no invented copy.
    assert.equal(kd.providerDescriptor('dropbox'), '');
});

test('the chooser head text carries the §4.1 intro and one entry per row', () => {
    const model = new kd.PickProviderModel(
        [{ kind: 'webdav', displayName: 'WebDAV / NAS', available: true }],
        'webdav',
        'webdav',
    );
    const head = model.headText();
    assert.equal(head.headline, 'Choose where your data is saved');
    assert.equal(
        head.intro,
        'This app will store its data in the place you pick. You can change it anytime.',
    );
    assert.equal(head.rows.length, 1);
    assert.equal(head.rows[0].selected, true);
    assert.equal(head.rows[0].current, true);
    assert.equal(head.rows[0].currentBadge, 'currently saving here');
});

test('a rendered row can be selected back, because that is the row a host draws', () => {
    // The documented flow renders `headText().rows` and hands the clicked row to
    // `select()`, so the projection has to carry the identity and the availability
    // back — otherwise Continue can never become enabled.
    const rows = [
        { kind: 'webdav', displayName: 'WebDAV / NAS', available: true },
        { kind: 'icloud', displayName: 'iCloud Drive (CloudKit container)', available: false },
    ];
    const model = new kd.PickProviderModel(rows, null);
    const rendered = model.headText().rows;
    assert.equal(rendered[0].kind, 'webdav');
    assert.equal(model.select(rendered[0]), true);
    assert.equal(model.canContinue, true);
    assert.equal(model.selection.kind, 'webdav');
    assert.equal(model.isSelected(rendered[0]), true);

    // The disabled row stays unpickable in both shapes.
    model.selectedKind = null;
    assert.equal(model.select(rendered[1]), false);
    assert.equal(model.select(rows[1]), false);
    assert.equal(model.select({}), false);
});

test('a model built from a client list copies it, so later edits cannot surprise', () => {
    const rows = [{ kind: 'webdav', displayName: 'WebDAV / NAS', available: true }];
    const model = new kd.PickProviderModel(rows);
    rows.push({ kind: 'onedrive', displayName: 'OneDrive', available: true });
    assert.equal(model.rows.length, 1);
});

test('snapshots are replaced, never patched, so a stale error cannot survive', () => {
    const controller = new kd.StorageStatusController();
    controller.applyEvent({ rawKind: StatusKind.ERROR, errorCode: KdCode.NETWORK, pending: 3, message: 'tls' });
    const failing = controller.snapshot;
    assert.equal(failing.status, StorageUiStatus.PROBLEM);
    assert.equal(failing.detail, "Couldn't reach the drive.");
    assert.equal(failing.diagnostic, 'tls');

    controller.applyEvent({ rawKind: StatusKind.IDLE, errorCode: 0, pending: 0, message: '' });
    const caught = controller.snapshot;
    assert.equal(caught.status, StorageUiStatus.IDLE);
    assert.equal(caught.detail, null, 'the old error line must not ride along');
    assert.equal(caught.diagnostic, null);
    assert.equal(caught.pending, 0);
    assert.notEqual(caught, failing);
    assert.ok(caught.lastSyncTimeMs > 0);
});

test('listeners see every published snapshot, and may unsubscribe from one', () => {
    const controller = new kd.StorageStatusController();
    const seen = [];
    const once = (snap) => {
        seen.push(snap.status);
        controller.removeListener(once);
    };
    controller.addListener(once);
    const all = (snap) => seen.push(`all:${snap.status}`);
    controller.addListener(all);

    controller.applyEvent({ rawKind: StatusKind.SYNCING, errorCode: 0, pending: 1, message: '' });
    controller.applyEvent({ rawKind: StatusKind.IDLE, errorCode: 0, pending: 0, message: '' });
    assert.deepEqual(seen, ['syncing', 'all:syncing', 'all:idle']);
});

test('a re-entrant listener is serialized by the runtime, not by a lock', () => {
    // Node runs one script at a time, so a listener that reads the controller
    // while an event is being applied always sees the previous snapshot: the
    // publish happens after the new state is stored, and nothing else can run
    // in between.
    const controller = new kd.StorageStatusController();
    const observed = [];
    controller.addListener((snap) => {
        observed.push([snap.status, controller.snapshot.status]);
    });
    controller.applyEvent({ rawKind: StatusKind.SYNCING, errorCode: 0, pending: 2, message: '' });
    assert.deepEqual(observed, [['syncing', 'syncing']]);
});

test('setTargetName and setVaultOn publish, and stay quiet when nothing changed', () => {
    const controller = new kd.StorageStatusController();
    const seen = [];
    controller.addListener((snap) => seen.push(snap));
    controller.setTargetName('Home NAS');
    controller.setVaultOn(true);
    controller.setVaultOn(true);
    controller.setTargetName('Home NAS');
    assert.equal(seen.length, 2);
    assert.equal(controller.snapshot.targetName, 'Home NAS');
    assert.equal(controller.snapshot.vaultOn, true);
});

test('attach seeds the card and publishes, so a re-bind cannot keep an old error', () => {
    // The documented way to build a card. The host renders the last snapshot its
    // listener received, so a seed that only wrote the field would leave the
    // previous client's headline and error line on screen until this client
    // fired its first event — a whole periodic pass away, or never.
    const fake = (retained) => ({
        unsubscribed: 0,
        lastStatus: () => retained,
        onStatus: () => {},
        offStatus() {
            this.unsubscribed += 1;
        },
    });
    const controller = new kd.StorageStatusController();
    const seen = [];
    controller.addListener((snap) => seen.push(snap));

    const failing = fake({ rawKind: StatusKind.ERROR, errorCode: KdCode.NETWORK, pending: 0, message: 'tls' });
    controller.attach(failing, { targetName: 'Home NAS' });
    assert.equal(controller.snapshot.status, StorageUiStatus.PROBLEM);
    assert.equal(controller.snapshot.targetName, 'Home NAS');
    assert.equal(seen.at(-1), controller.snapshot, 'attach must publish the seed, not only store it');

    const fresh = fake(null);
    controller.attach(fresh);
    assert.equal(controller.snapshot.status, StorageUiStatus.IDLE);
    assert.equal(controller.snapshot.detail, null, 'the previous client\'s error line must not survive');
    assert.equal(seen.at(-1).status, StorageUiStatus.IDLE, 'the re-bind has to publish its baseline');
    assert.equal(controller.snapshot.targetName, 'Home NAS', 'the target name is the host\'s, not the client\'s');
    assert.equal(failing.unsubscribed, 1, 're-binding has to release the previous subscription');

    controller.detach();
    assert.equal(fresh.unsubscribed, 1);
});

test('retry falls back to the problem line when the action throws a core error', () => {
    const { KylinDriverError } = kd;
    const controller = new kd.StorageStatusController({
        onRetry: () => {
            throw new KylinDriverError(KdCode.NETWORK, 'connection reset', 'sync');
        },
    });
    controller.retry();
    assert.equal(controller.snapshot.status, StorageUiStatus.PROBLEM);
    assert.equal(controller.snapshot.detail, "Couldn't reach the drive.");
    assert.equal(controller.snapshot.diagnostic, 'connection reset');
});

test('retry survives a non-core throw', () => {
    const controller = new kd.StorageStatusController({
        onRetry: () => {
            throw new Error('host bug');
        },
    });
    controller.retry();
    assert.equal(controller.snapshot.status, StorageUiStatus.PROBLEM);
    assert.match(controller.snapshot.diagnostic, /host bug/);
});

test('retry without an action does nothing, so a headless card cannot wedge', () => {
    const controller = new kd.StorageStatusController();
    controller.retry();
    assert.equal(controller.snapshot.status, StorageUiStatus.IDLE);
});

test('toStatusEvent names the kinds it knows and keeps the raw value', () => {
    assert.equal(kd.toStatusEvent(null), null);
    const event = kd.toStatusEvent({ kind: 1, providerId: 'p', pending: 2, total: 3, errorCode: 0, message: '' });
    assert.equal(event.kind, 'syncing');
    assert.equal(event.rawKind, 1);
    assert.equal(kd.toStatusEvent({ kind: 42, providerId: '', pending: 0, total: 0, errorCode: 0, message: '' }).kind, 'unknown_42');
});
