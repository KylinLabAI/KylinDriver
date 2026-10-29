/// Thin Dart/Flutter binding over the `libkylindriver` C ABI.
///
/// Exposes the [StorageClient] facade plus the two UI components from
/// ui_design.md — the [pickProvider] chooser (§4.1) and the [StorageStatusCard]
/// sync indicator (§4.6). All storage, sync, conflict and crypto behaviour
/// lives in the Rust core behind [KdBindings].
library;

export 'src/bindings.dart'
    show
        KdBindings,
        KdResult,
        kdOk,
        statusIdle,
        statusSyncing,
        statusProgress,
        statusError,
        statusAuthRequired;
export 'src/client.dart'
    show StorageClient, Provider, ProviderRow, StatusEvent, statusNameFor;
export 'src/error.dart' show KylinDriverError, KdCode;
export 'src/pick_provider.dart'
    show pickProvider, PickProviderDialog, providerDescriptor, providerTitle;
export 'src/status.dart' show StorageStatusController, StorageSnapshot, StorageUiStatus;
export 'src/storage_status_card.dart' show StorageStatusCard;
