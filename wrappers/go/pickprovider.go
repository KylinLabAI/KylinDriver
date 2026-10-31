package kylindriver

// The `PickProvider` storage chooser (ui_design §4.1) as a headless model.
//
// Go ships no UI toolkit, so the binding is the model plus the copy below: a
// host renders it with a terminal list, a Gio/Fyne view or an embedded web
// view, and every rule lives here so it is testable without a UI host and
// identical across toolkits.

// ProviderDescriptor is the short, honest description line per kind (§4.1).
// An unknown kind yields an empty line rather than a guess.
func ProviderDescriptor(kind string) string {
	switch kind {
	case "webdav":
		return "Synology · QNAP · TrueNAS · Jianguoyun · …"
	case "google_drive":
		return "Sign in with your Google account"
	case "onedrive":
		return "Sign in with Microsoft"
	case "huawei_drive":
		return "Sign in with your HUAWEI ID"
	// §3.12: never imply access to the rest of the user's iCloud Drive.
	case "icloud":
		return "No access to the rest of iCloud Drive"
	default:
		return ""
	}
}

// ProviderTitle is the user-facing title for a chooser row. The iCloud row is
// labelled with the honest, container-scoped phrase (§3.12) rather than the
// core's internal display name, which would imply whole-Drive access.
func ProviderTitle(row ProviderInfo) string {
	if row.Kind == "icloud" {
		return "This app's space in your iCloud"
	}
	return row.DisplayName
}

// ProviderRow is the strings one chooser row renders. Kind is carried along
// because a host selects the row it drew, and Select needs that identity back.
type ProviderRow struct {
	Kind          string
	Title         string
	Descriptor    string
	Selected      bool
	Current       bool
	Enabled       bool
	ContinueLabel string
	CancelLabel   string
	CurrentBadge  string
}

// ChooserHead is the heading, the intro and the rendered rows of the panel.
type ChooserHead struct {
	Headline string
	Intro    string
	Rows     []ProviderRow
}

// PickProviderModel is the chooser's selection state. Rows are exactly the
// compiled-in providers the core returned — absent connectors are not listed.
type PickProviderModel struct {
	rows         []ProviderInfo
	currentKind  string
	selectedKind string
}

// NewPickProviderModel builds the model over the core's rows. currentKind is the
// provider currently in use ("" for none).
func NewPickProviderModel(rows []ProviderInfo, currentKind string) *PickProviderModel {
	return &PickProviderModel{
		rows:        append([]ProviderInfo{}, rows...),
		currentKind: currentKind,
	}
}

// Rows is a copy of the rows the model was built with.
func (m *PickProviderModel) Rows() []ProviderInfo {
	return append([]ProviderInfo{}, m.rows...)
}

// SelectedKind is the currently selected kind, or "".
func (m *PickProviderModel) SelectedKind() string {
	return m.selectedKind
}

// Selection is the selected row once it is usable. The boolean is false while
// nothing usable is picked.
func (m *PickProviderModel) Selection() (ProviderInfo, bool) {
	if m.selectedKind == "" {
		return ProviderInfo{}, false
	}
	for _, row := range m.rows {
		if row.Kind == m.selectedKind && row.Available {
			return row, true
		}
	}
	return ProviderInfo{}, false
}

// CanContinue enables the "Continue" button only once a usable row is picked.
func (m *PickProviderModel) CanContinue() bool {
	_, ok := m.Selection()
	return ok
}

// Select picks the row the host drew. The kind is resolved against the model's
// own rows instead of trusting the row's Enabled flag, so a row copied from
// somewhere else — or one whose connector went away since it was rendered —
// cannot be picked: connecting could only fail.
func (m *PickProviderModel) Select(row ProviderRow) bool {
	if row.Kind == "" {
		return false
	}
	for _, candidate := range m.rows {
		if candidate.Kind == row.Kind && candidate.Available {
			m.selectedKind = row.Kind
			return true
		}
	}
	return false
}

// SelectKind is Select without a rendered row, for a host that keeps only the
// kind.
func (m *PickProviderModel) SelectKind(kind string) bool {
	return m.Select(ProviderRow{Kind: kind})
}

// Head renders the panel's heading, intro and rows.
func (m *PickProviderModel) Head() ChooserHead {
	rows := make([]ProviderRow, 0, len(m.rows))
	for _, row := range m.rows {
		rows = append(rows, ProviderRow{
			Kind:          row.Kind,
			Title:         ProviderTitle(row),
			Descriptor:    ProviderDescriptor(row.Kind),
			Selected:      m.selectedKind == row.Kind,
			Current:       m.currentKind == row.Kind,
			Enabled:       row.Available,
			ContinueLabel: "Continue",
			CancelLabel:   "Cancel",
			CurrentBadge:  "currently saving here",
		})
	}
	return ChooserHead{
		Headline: "Choose where your data is saved",
		Intro:    "This app will store its data in the place you pick. You can change it anytime.",
		Rows:     rows,
	}
}
