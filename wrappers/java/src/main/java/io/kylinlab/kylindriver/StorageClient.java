package io.kylinlab.kylindriver;

import com.sun.jna.Memory;
import com.sun.jna.Pointer;
import com.sun.jna.ptr.ByteByReference;
import com.sun.jna.ptr.IntByReference;
import com.sun.jna.ptr.LongByReference;
import com.sun.jna.ptr.PointerByReference;

import java.util.ArrayList;
import java.util.Collections;
import java.util.List;

/**
 * Thin convenience layer over {@link Abi}: argument marshalling and the
 * documented two-call buffer protocol only. No behaviour is implemented here;
 * every observation comes from the Rust core.
 */
public final class StorageClient implements AutoCloseable {

    /** Configuration forwarded to {@code kd_client_new}; mirrors the C struct. */
    public static final class Config {
        public String dataDir;
        public long intervalMs;
        public boolean onReconnect = true;
        public boolean meteredOk = true;
        public int logLevel = 2;

        public Config(String dataDir) {
            this.dataDir = dataDir;
        }
    }

    public static final class KylinDriverException extends RuntimeException {
        private final int code;

        public KylinDriverException(int code, String message) {
            super(KylinDriver.errorName(code) + ": " + message);
            this.code = code;
        }

        public int code() {
            return code;
        }

        public String name() {
            return KylinDriver.errorName(code);
        }
    }

    public static final class GetOutcome {
        public final int code;
        public final byte[] data;
        public final long outLen;

        GetOutcome(int code, byte[] data, long outLen) {
            this.code = code;
            this.data = data;
            this.outLen = outLen;
        }
    }

    public static final class ListOutcome {
        public final int code;
        public final String json;
        public final String next;
        public final int total;
        public final int outLen;

        ListOutcome(int code, String json, String next, int total, int outLen) {
            this.code = code;
            this.json = json;
            this.next = next;
            this.total = total;
            this.outLen = outLen;
        }
    }

    public static final class ConnectOutcome {
        public final int code;
        public final Pointer provider;

        ConnectOutcome(int code, Pointer provider) {
            this.code = code;
            this.provider = provider;
        }
    }

    public static final class QueueStats {
        public final int code;
        public final int pending;
        public final long oldestMs;

        QueueStats(int code, int pending, long oldestMs) {
            this.code = code;
            this.pending = pending;
            this.oldestMs = oldestMs;
        }
    }

    public static final class VaultStatus {
        public final int code;
        public final boolean enabled;

        VaultStatus(int code, boolean enabled) {
            this.code = code;
            this.enabled = enabled;
        }
    }

    public static final class StatusSnapshot {
        public final int kind;
        public final String providerId;
        public final int pending;
        public final int total;
        public final int errorCode;
        public final String message;

        StatusSnapshot(Abi.StatusEvent event) {
            this.kind = event.kind;
            this.providerId = event.providerIdText();
            this.pending = event.pending;
            this.total = event.total;
            this.errorCode = event.errorCode;
            this.message = event.messageText();
        }
    }

    public static final class StatusOutcome {
        public final int code;
        public final StatusSnapshot event;

        StatusOutcome(int code, StatusSnapshot event) {
            this.code = code;
            this.event = event;
        }
    }

    private final Abi abi;
    private final Pointer client;
    private final List<StatusSnapshot> events =
        Collections.synchronizedList(new ArrayList<>());
    private volatile boolean subscribed;
    private volatile boolean closed;
    private Abi.StatusCallback statusCallback;

    private StorageClient(Abi abi, Pointer client) {
        this.abi = abi;
        this.client = client;
    }

    public static StorageClient open(Config config) {
        Abi abi = KylinDriver.abi();
        Abi.ClientConfig nativeConfig = new Abi.ClientConfig();
        nativeConfig.dataDir = config.dataDir;
        nativeConfig.intervalMs = config.intervalMs;
        nativeConfig.onReconnect = (byte) (config.onReconnect ? 1 : 0);
        nativeConfig.meteredOk = (byte) (config.meteredOk ? 1 : 0);
        nativeConfig.logLevel = config.logLevel;
        PointerByReference out = new PointerByReference();
        int code = abi.kd_client_new(nativeConfig, out);
        if (code != KylinDriver.KD_OK) {
            throw new KylinDriverException(code, "kd_client_new(" + config.dataDir + ")");
        }
        Pointer handle = out.getValue();
        if (handle == null) {
            throw new KylinDriverException(KylinDriver.KD_E_INTERNAL,
                "kd_client_new returned a null handle");
        }
        return new StorageClient(abi, handle);
    }

    public Pointer pointer() {
        return client;
    }

    public Abi abi() {
        return abi;
    }

    @Override
    public void close() {
        // `AutoCloseable` and an explicit close can meet on the same instance;
        // freeing the handle twice would be a double free.
        if (closed) {
            return;
        }
        closed = true;
        if (subscribed) {
            abi.kd_status_unsubscribe(client);
            subscribed = false;
        }
        abi.kd_client_free(client);
    }

    // -- provider registry --------------------------------------------------

    public int providerCount() {
        IntByReference out = new IntByReference();
        int code = abi.kd_provider_count(client, out);
        if (code != KylinDriver.KD_OK) {
            throw new KylinDriverException(code, "kd_provider_count");
        }
        return out.getValue();
    }

    public Abi.ProviderInfo providerInfo(int index) {
        Abi.ProviderInfo out = new Abi.ProviderInfo();
        out.write();
        int code = abi.kd_provider_info_get(client, index, out);
        if (code != KylinDriver.KD_OK) {
            throw new KylinDriverException(code, "kd_provider_info_get(" + index + ")");
        }
        out.read();
        return out;
    }

    public Abi.ProbeResult probe(String kind) {
        Abi.ProbeResult out = new Abi.ProbeResult();
        out.write();
        int code = abi.kd_provider_probe(client, kind, out);
        if (code != KylinDriver.KD_OK) {
            throw new KylinDriverException(code, "kd_provider_probe(" + kind + ")");
        }
        out.read();
        return out;
    }

    // -- provider lifecycle -------------------------------------------------

    public ConnectOutcome connectRaw(String kind, String label, String endpoint, String user,
                                     String password) {
        Abi.ConnectRequest request =
            new Abi.ConnectRequest(kind, label, endpoint, user, password);
        request.write();
        PointerByReference out = new PointerByReference();
        int code = abi.kd_provider_connect(client, request, out);
        return new ConnectOutcome(code, out.getValue());
    }

    public Pointer connect(String endpoint, String user, String password) {
        ConnectOutcome outcome = connectRaw("webdav", "webdav", endpoint, user, password);
        if (outcome.code != KylinDriver.KD_OK) {
            throw new KylinDriverException(outcome.code, "kd_provider_connect");
        }
        if (outcome.provider == null) {
            throw new KylinDriverException(KylinDriver.KD_E_INTERNAL,
                "kd_provider_connect returned a null handle");
        }
        return outcome.provider;
    }

    public int disconnect(Pointer provider) {
        return abi.kd_provider_disconnect(client, provider);
    }

    public void freeProvider(Pointer provider) {
        abi.kd_provider_free(provider);
    }

    // -- storage ------------------------------------------------------------

    public int put(Pointer provider, String path, byte[] data) {
        Memory buffer = new Memory(Math.max(1, data.length));
        buffer.write(0, data, 0, data.length);
        return abi.kd_put(client, provider, path, buffer, data.length);
    }

    /** One {@code kd_get} call with an explicit capacity ({@code 0} passes a null buffer). */
    public GetOutcome getRaw(Pointer provider, String path, long cap) {
        LongByReference needed = new LongByReference();
        Memory buffer = cap > 0 ? new Memory(cap) : null;
        int code = abi.kd_get(client, provider, path, buffer, cap, needed);
        long outLen = needed.getValue();
        byte[] data = null;
        if (code == KylinDriver.KD_OK) {
            if (cap == 0) {
                data = new byte[0];
            } else if (outLen > 0) {
                data = buffer.getByteArray(0, (int) outLen);
            } else {
                data = new byte[0];
            }
        }
        return new GetOutcome(code, data, outLen);
    }

    /** The documented two-call read: size probe, then the payload. */
    public GetOutcome get(Pointer provider, String path) {
        GetOutcome probe = getRaw(provider, path, 0);
        if (probe.code == KylinDriver.KD_E_BUFFER_TOO_SMALL && probe.outLen > 0) {
            return getRaw(provider, path, probe.outLen);
        }
        return probe;
    }

    /**
     * {@code kd_get} with a null buffer but a non-zero capacity, which the
     * contract rejects as {@code KD_E_INVALID_ARG}.
     */
    public int getNullOut(Pointer provider, String path) {
        LongByReference needed = new LongByReference();
        return abi.kd_get(client, provider, path, null, 64, needed);
    }

    public ListOutcome listRaw(Pointer provider, String prefix, int cap) {
        Abi.ListPage page = new Abi.ListPage();
        page.write();
        IntByReference needed = new IntByReference();
        Memory buffer = cap > 0 ? new Memory(cap) : null;
        int code = abi.kd_list(client, provider, prefix, page, buffer, cap, needed);
        page.read();
        byte[] bytes = null;
        if (code == KylinDriver.KD_OK && buffer != null && needed.getValue() > 0) {
            bytes = buffer.getByteArray(0, needed.getValue());
        }
        String json = bytes == null ? null : new String(bytes, java.nio.charset.StandardCharsets.UTF_8);
        return new ListOutcome(code, json, page.nextText(), page.total, needed.getValue());
    }

    public ListOutcome list(Pointer provider, String prefix) {
        ListOutcome probe = listRaw(provider, prefix, 0);
        if (probe.code == KylinDriver.KD_E_BUFFER_TOO_SMALL && probe.outLen > 0) {
            return listRaw(provider, prefix, probe.outLen);
        }
        return probe;
    }

    public int delete(Pointer provider, String path) {
        return abi.kd_delete(client, provider, path);
    }

    public int sync(Pointer provider) {
        return abi.kd_sync(client, provider, null);
    }

    public int sync(Pointer provider, boolean restoreProbe) {
        Abi.SyncOptions options = new Abi.SyncOptions(restoreProbe);
        options.write();
        return abi.kd_sync(client, provider, options);
    }

    public QueueStats queueStats() {
        IntByReference pending = new IntByReference();
        LongByReference oldest = new LongByReference();
        int code = abi.kd_queue_stats(client, pending, oldest);
        return new QueueStats(code, pending.getValue(), oldest.getValue());
    }

    // -- vault --------------------------------------------------------------

    public int vaultEnable(Pointer provider, String passphrase) {
        return abi.kd_vault_enable(client, provider, passphrase);
    }

    public int vaultDisable(Pointer provider, String passphrase) {
        return abi.kd_vault_disable(client, provider, passphrase);
    }

    public VaultStatus vaultStatus(Pointer provider) {
        ByteByReference enabled = new ByteByReference();
        int code = abi.kd_vault_status(client, provider, enabled);
        return new VaultStatus(code, enabled.getValue() != 0);
    }

    // -- status stream ------------------------------------------------------

    public int statusSubscribe() {
        // JNA keeps callbacks in a weak reference, while the core keeps the
        // native trampoline alive for its whole lifetime; this wrapper must
        // own the strong reference or a GC can collect the callback mid-stream.
        if (statusCallback == null) {
            statusCallback = (user, event) -> events.add(new StatusSnapshot(event));
        }
        int code = abi.kd_status_subscribe(client, statusCallback, null);
        subscribed = code == KylinDriver.KD_OK;
        return code;
    }

    public int statusUnsubscribe() {
        int code = abi.kd_status_unsubscribe(client);
        subscribed = false;
        return code;
    }

    public List<StatusSnapshot> events() {
        synchronized (events) {
            return new ArrayList<>(events);
        }
    }

    public StatusOutcome statusLast() {
        Abi.StatusEvent event = new Abi.StatusEvent();
        event.write();
        int code = abi.kd_status_last(client, event);
        if (code != KylinDriver.KD_OK) {
            return new StatusOutcome(code, null);
        }
        event.read();
        return new StatusOutcome(code, new StatusSnapshot(event));
    }
}
