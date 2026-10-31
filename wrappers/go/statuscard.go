package kylindriver

import "time"

// CardText is the three strings one card state renders.
type CardText struct {
	Glyph    string
	Headline string
	Subtitle string
}

// StatusCardText renders the inline persistent indicator (§4.6). An unknown
// state still renders the problem wording rather than nothing.
func StatusCardText(snapshot Snapshot) CardText {
	switch snapshot.Status {
	case UIIdle:
		subtitle := "Saved"
		if snapshot.TargetName != "" {
			subtitle = "Saved to " + snapshot.TargetName
		}
		return CardText{Glyph: "✓", Headline: "All caught up", Subtitle: subtitle}
	case UISyncing:
		// A pass announces itself before it knows how much is queued, so a zero
		// count must not read "0 items waiting".
		subtitle := "Checking for changes…"
		if snapshot.Pending == 1 {
			subtitle = "1 item waiting"
		} else if snapshot.Pending > 1 {
			subtitle = itoa(uint64(snapshot.Pending)) + " items waiting"
		}
		return CardText{Glyph: "⇄", Headline: "Syncing…", Subtitle: subtitle}
	case UIProblem:
		detail := snapshot.Detail
		if detail == "" {
			detail = "Couldn't reach the drive."
		}
		return CardText{Glyph: "⚠", Headline: "Problem syncing", Subtitle: detail}
	case UISignInNeeded:
		detail := snapshot.Detail
		if detail == "" {
			detail = "Please sign in again."
		}
		return CardText{Glyph: "🔑", Headline: "Sign-in needed", Subtitle: detail}
	default:
		detail := snapshot.Detail
		if detail == "" {
			detail = "Something went wrong. We'll try again."
		}
		return CardText{Glyph: "⚠", Headline: "Problem syncing", Subtitle: detail}
	}
}

// FormatSyncTime is `HH:mm:ss` in the host's time zone, for the expanded row.
func FormatSyncTime(at time.Time) string {
	return at.Format("15:04:05")
}

// LockGlyph is the privacy-lock glyph shown beside the headline (§4.5), or "".
func LockGlyph(snapshot Snapshot) string {
	if snapshot.VaultOn {
		return "🔒"
	}
	return ""
}

// StatusDetailLines is the expandable row's lines (§4.6): target, pending count,
// last sync, the plain sentence, and — last, and only there — the core's own
// technical message.
func StatusDetailLines(snapshot Snapshot) []string {
	lines := make([]string, 0, 5)
	if snapshot.TargetName != "" {
		lines = append(lines, "Target: "+snapshot.TargetName)
	}
	lines = append(lines, "Pending: "+itoa(uint64(snapshot.Pending)))
	if !snapshot.LastSync.IsZero() {
		lines = append(lines, "Last sync: "+FormatSyncTime(snapshot.LastSync))
	}
	if snapshot.Detail != "" {
		lines = append(lines, snapshot.Detail)
	}
	// The core's message is technical, so it stays below the plain line instead
	// of becoming the subtitle.
	if snapshot.Diagnostic != "" {
		lines = append(lines, snapshot.Diagnostic)
	}
	return lines
}
