// The `§4.6` inline persistent status indicator as a headless model — the
// JavaScript twin of wrappers/go/statuscard.go + status.go. Copy is byte-identical
// across wrappers; the pure functions below turn a core status event into the four
// card states and their plain-language sentences.

// StatusKind mirrors the core's event kinds (model.rs, repr i32).
export const StatusKind = {
  Idle: 0,
  Syncing: 1,
  Progress: 2,
  Error: 3,
  AuthRequired: 4,
};

// Code mirrors the stable C ABI result table (error.rs §3.8).
export const Code = {
  OK: 0,
  InvalidArg: 1,
  BufferTooSmall: 2,
  NotFound: 3,
  ProviderUnavailable: 4,
  AuthRequired: 5,
  Network: 6,
  Stale: 7,
  Vault: 8,
  QueueFull: 9,
  Storage: 10,
  Unsupported: 11,
  Internal: 12,
};

// The four card states.
export const UI = {
  Idle: "idle",
  Syncing: "syncing",
  Problem: "problem",
  SignInNeeded: "sign_in_needed",
};

// plainStatusDetail is the §4.6 sentence for a failure. The core's message
// (URLs, "access token expired", …) is technical, so it is not used here.
export function plainStatusDetail(kind, code) {
  if (kind === StatusKind.AuthRequired || code === Code.AuthRequired) {
    return "Please sign in again.";
  }
  switch (code) {
    case Code.Network:
      return "Couldn't reach the drive.";
    case Code.Storage:
      return "Couldn't save on this device.";
    case Code.Vault:
      return "Your privacy passphrase is needed.";
    case Code.QueueFull:
      return "This device is busy. We'll retry shortly.";
    default:
      return "Something went wrong. We'll try again.";
  }
}

// uiStatusFor maps one event to a card state. An unknown future kind folds into
// problem rather than silently disappearing.
export function uiStatusFor(event) {
  // An auth failure is a sign-in problem whichever kind carries it: the queue
  // flush reports it as `error` with KD_E_AUTH_REQUIRED.
  if (event.errorCode === Code.AuthRequired) {
    return UI.SignInNeeded;
  }
  switch (event.kind) {
    case StatusKind.Idle:
      return UI.Idle;
    case StatusKind.Syncing:
    case StatusKind.Progress:
      return UI.Syncing;
    case StatusKind.Error:
      return UI.Problem;
    case StatusKind.AuthRequired:
      return UI.SignInNeeded;
    default:
      return UI.Problem;
  }
}

// statusCardText renders the inline persistent indicator (§4.6). An unknown
// state still renders the problem wording rather than nothing.
export function statusCardText(snapshot) {
  switch (snapshot.status) {
    case UI.Idle: {
      let subtitle = "Saved";
      if (snapshot.targetName) {
        subtitle = "Saved to " + snapshot.targetName;
      }
      return { glyph: "✓", headline: "All caught up", subtitle };
    }
    case UI.Syncing: {
      // A pass announces itself before it knows how much is queued, so a zero
      // count must not read "0 items waiting".
      let subtitle = "Checking for changes…";
      if (snapshot.pending === 1) {
        subtitle = "1 item waiting";
      } else if (snapshot.pending > 1) {
        subtitle = snapshot.pending + " items waiting";
      }
      return { glyph: "⇄", headline: "Syncing…", subtitle };
    }
    case UI.Problem: {
      let detail = snapshot.detail;
      if (!detail) {
        detail = "Couldn't reach the drive.";
      }
      return { glyph: "⚠", headline: "Problem syncing", subtitle: detail };
    }
    case UI.SignInNeeded: {
      let detail = snapshot.detail;
      if (!detail) {
        detail = "Please sign in again.";
      }
      return { glyph: "🔑", headline: "Sign-in needed", subtitle: detail };
    }
    default: {
      let detail = snapshot.detail;
      if (!detail) {
        detail = "Something went wrong. We'll try again.";
      }
      return { glyph: "⚠", headline: "Problem syncing", subtitle: detail };
    }
  }
}

// lockGlyph is the privacy-lock glyph shown beside the headline (§4.5), or "".
export function lockGlyph(snapshot) {
  return snapshot.vaultOn ? "🔒" : "";
}

// statusDetailLines is the expandable row's lines (§4.6): target, pending count,
// last sync, the plain sentence, and — last, and only there — the core's own
// technical message.
export function statusDetailLines(snapshot) {
  const lines = [];
  if (snapshot.targetName) {
    lines.push("Target: " + snapshot.targetName);
  }
  lines.push("Pending: " + (snapshot.pending ?? 0));
  if (snapshot.lastSync) {
    lines.push("Last sync: " + snapshot.lastSync);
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
