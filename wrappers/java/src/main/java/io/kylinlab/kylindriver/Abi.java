package io.kylinlab.kylindriver;

import com.sun.jna.Callback;
import com.sun.jna.Library;
import com.sun.jna.Pointer;
import com.sun.jna.Structure;
import com.sun.jna.Structure.FieldOrder;
import com.sun.jna.ptr.ByteByReference;
import com.sun.jna.ptr.IntByReference;
import com.sun.jna.ptr.LongByReference;
import com.sun.jna.ptr.PointerByReference;

/**
 * One-to-one JNA mirror of the generated header (`build/include/kylindriver.h`).
 *
 * <p>Nothing here is storage logic: every method is the C symbol of the same
 * name, with the same argument order. C {@code bool} fields are mirrored as a
 * {@code byte} because JNA maps Java {@code boolean} to a 32-bit integer.
 */
public interface Abi extends Library {

    /** {@code kd_kv_get_cb}: {@code (void *user, const char *key, char *buf, uint32_t cap, uint32_t *out_len)}. */
    interface KvGet extends Callback {
        int invoke(Pointer user, String key, Pointer buf, int cap, IntByReference outLen);
    }

    /** {@code kd_kv_set_cb}: {@code (void *user, const char *key, const char *value)}. */
    interface KvSet extends Callback {
        int invoke(Pointer user, String key, String value);
    }

    /** {@code kd_kv_del_cb}: {@code (void *user, const char *key)}. */
    interface KvDel extends Callback {
        int invoke(Pointer user, String key);
    }

    /** {@code kd_kv_list_cb}: {@code (void *user, const char *prefix, char *buf, uint32_t cap, uint32_t *out_len)}. */
    interface KvList extends Callback {
        int invoke(Pointer user, String prefix, Pointer buf, int cap, IntByReference outLen);
    }

    /** {@code kd_status_cb}: {@code (void *user_data, const kd_status_event *event)}. */
    interface StatusCallback extends Callback {
        void invoke(Pointer user, StatusEvent event);
    }

    @FieldOrder({"dataDir", "intervalMs", "onReconnect", "meteredOk", "logLevel",
            "logger", "kvUser", "kvGet", "kvSet", "kvDel", "kvList"})
    class ClientConfig extends Structure {
        public String dataDir;
        public long intervalMs;
        public byte onReconnect;
        public byte meteredOk;
        public int logLevel;
        public Pointer logger;
        public Pointer kvUser;
        public KvGet kvGet;
        public KvSet kvSet;
        public KvDel kvDel;
        public KvList kvList;

        public ClientConfig() {
            super();
        }
    }

    @FieldOrder({"kind", "label", "displayName", "available"})
    class ProviderInfo extends Structure {
        public byte[] kind = new byte[32];
        public byte[] label = new byte[64];
        public byte[] displayName = new byte[96];
        public byte available;

        public ProviderInfo() {
            super();
        }

        public String kindText() {
            return Abi.text(kind);
        }

        public String labelText() {
            return Abi.text(label);
        }

        public String displayNameText() {
            return Abi.text(displayName);
        }

        public boolean isAvailable() {
            return available != 0;
        }
    }

    @FieldOrder({"available", "detail"})
    class ProbeResult extends Structure {
        public byte available;
        public byte[] detail = new byte[128];

        public ProbeResult() {
            super();
        }

        public boolean isAvailable() {
            return available != 0;
        }

        public String detailText() {
            return Abi.text(detail);
        }
    }

    @FieldOrder({"kind", "label", "endpoint", "username", "password"})
    class ConnectRequest extends Structure {
        public String kind;
        public String label;
        public String endpoint;
        public String username;
        public String password;

        public ConnectRequest(String kind, String label, String endpoint, String username, String password) {
            super();
            this.kind = kind;
            this.label = label;
            this.endpoint = endpoint;
            this.username = username;
            this.password = password;
        }
    }

    @FieldOrder({"next", "total"})
    class ListPage extends Structure {
        public byte[] next = new byte[64];
        public int total;

        public ListPage() {
            super();
        }

        public String nextText() {
            return Abi.text(next);
        }
    }

    @FieldOrder({"restoreProbe"})
    class SyncOptions extends Structure {
        public byte restoreProbe;

        public SyncOptions(boolean restoreProbe) {
            super();
            this.restoreProbe = (byte) (restoreProbe ? 1 : 0);
        }
    }

    @FieldOrder({"kind", "providerId", "pending", "total", "errorCode", "message"})
    class StatusEvent extends Structure {
        public int kind;
        public byte[] providerId = new byte[64];
        public int pending;
        public int total;
        public int errorCode;
        public byte[] message = new byte[256];

        public StatusEvent() {
            super();
        }

        public String providerIdText() {
            return Abi.text(providerId);
        }

        public String messageText() {
            return Abi.text(message);
        }
    }

    /** NUL-terminated fixed buffer to a Java string (UTF-8). */
    static String text(byte[] buffer) {
        int end = 0;
        while (end < buffer.length && buffer[end] != 0) {
            end++;
        }
        return new String(buffer, 0, end, java.nio.charset.StandardCharsets.UTF_8);
    }

    int kd_icloud_call(Pointer request, long requestLen, PointerByReference response, LongByReference responseLen);

    void kd_icloud_free(Pointer response, long responseLen);

    int kd_client_new(ClientConfig cfg, PointerByReference outClient);

    void kd_client_free(Pointer client);

    int kd_provider_count(Pointer client, IntByReference outN);

    int kd_provider_info_get(Pointer client, int index, ProviderInfo out);

    int kd_provider_probe(Pointer client, String kind, ProbeResult out);

    int kd_provider_connect(Pointer client, ConnectRequest request, PointerByReference outProvider);

    int kd_provider_disconnect(Pointer client, Pointer provider);

    void kd_provider_free(Pointer provider);

    int kd_provider_oauth_start(Pointer client, String kind, Pointer urlBuf, int cap, IntByReference outLen);

    int kd_provider_oauth_complete(Pointer client, String redirectUrl);

    int kd_put(Pointer client, Pointer provider, String uri, Pointer data, long len);

    int kd_get(Pointer client, Pointer provider, String uri, Pointer buf, long cap, LongByReference outLen);

    int kd_list(Pointer client, Pointer provider, String prefix, ListPage page, Pointer buf, int cap,
                IntByReference outLen);

    int kd_delete(Pointer client, Pointer provider, String uri);

    int kd_sync(Pointer client, Pointer provider, SyncOptions options);

    int kd_queue_stats(Pointer client, IntByReference outPending, LongByReference outOldestMs);

    int kd_vault_enable(Pointer client, Pointer provider, String passphrase);

    int kd_vault_disable(Pointer client, Pointer provider, String passphrase);

    int kd_vault_status(Pointer client, Pointer provider, ByteByReference outEnabled);

    int kd_status_subscribe(Pointer client, StatusCallback cb, Pointer userData);

    int kd_status_unsubscribe(Pointer client);

    int kd_status_last(Pointer client, StatusEvent out);

    String kd_error_message(int code);

    int kd_version();
}
