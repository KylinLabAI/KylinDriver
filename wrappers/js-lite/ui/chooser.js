// The `§4.1` "PickProvider" storage chooser as a headless model — the JavaScript
// twin of wrappers/go/pickprovider.go. All copy is byte-identical across wrappers
// (ui_design.md §4.1); a host renders these strings with any widget and every rule
// lives here so it is testable without a UI host and identical across toolkits.

export const CHOOSER_HEADLINE = "Choose where your data is saved";
export const CHOOSER_INTRO =
  "This app will store its data in the place you pick. You can change it anytime.";
export const CONTINUE_LABEL = "Continue";
export const CANCEL_LABEL = "Cancel";
export const CURRENT_BADGE = "currently saving here";

// ProviderDescriptor is the short, honest description line per kind (§4.1).
// An unknown kind yields an empty line rather than a guess.
export function providerDescriptor(kind) {
  switch (kind) {
    case "webdav":
      return "Synology · QNAP · TrueNAS · Jianguoyun · …";
    case "google_drive":
      return "Sign in with your Google account";
    case "onedrive":
      return "Sign in with Microsoft";
    case "huawei_drive":
      return "Sign in with your HUAWEI ID";
    // §3.12: never imply access to the rest of the user's iCloud Drive.
    case "icloud":
      return "No access to the rest of iCloud Drive";
    default:
      return "";
  }
}

// ProviderTitle is the user-facing title for a chooser row. The iCloud row is
// labelled with the honest, container-scoped phrase (§3.12) rather than the
// core's internal display name, which would imply whole-Drive access.
export function providerTitle(row) {
  if (row.kind === "icloud") {
    return "This app's space in your iCloud";
  }
  return row.displayName;
}

// canContinue is true only once a usable (available) row is picked — a row copied
// from elsewhere, or one whose connector went away, can never be selected.
export function canContinue(providers, selectedKind) {
  if (!selectedKind) {
    return false;
  }
  return providers.some((row) => row.kind === selectedKind && row.available);
}

// renderChooser builds the panel's headline, intro, and rows from the core's
// provider registry. `currentKind` is the provider in use ("" for none);
// `selectedKind` is the row highlighted for Continue.
export function renderChooser(providers, currentKind = "", selectedKind = "") {
  const rows = providers.map((row) => ({
    kind: row.kind,
    title: providerTitle(row),
    descriptor: providerDescriptor(row.kind),
    selected: selectedKind === row.kind,
    current: currentKind === row.kind,
    enabled: !!row.available,
    continueLabel: CONTINUE_LABEL,
    cancelLabel: CANCEL_LABEL,
    currentBadge: CURRENT_BADGE,
  }));
  return { headline: CHOOSER_HEADLINE, intro: CHOOSER_INTRO, rows };
}
