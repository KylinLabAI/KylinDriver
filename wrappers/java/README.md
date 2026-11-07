# KylinDriver Java wrapper (JNA)

Thin JNA binding over the generated C ABI (`build/include/kylindriver.h`).
There is no storage, sync or crypto logic here: `Abi` mirrors every C symbol
and struct, and `StorageClient` only marshals arguments and the documented
two-call buffer protocol. The native library is resolved at runtime; it is
never linked at build time, which is what makes the missing-library contract
(`XE-20`) possible.

## Layout

| File | Contents |
|---|---|
| `Abi.java` | JNA `Library` interface + the seven POD structs + four KV callbacks + the status callback |
| `KylinDriver.java` | Library resolution, the 24 core symbols, result codes, `kd_error_message` |
| `StorageClient.java` | Thin convenience layer (client/provider/storage/vault/status) |

## Build

The module is standalone. JNA 5.14.0 resolves from the local Maven cache or
Maven Central:

```powershell
gradle -p wrappers/java build --offline
```

Artifacts land under `build/java/` so `build/` stays the single artifact root.

## Load

`KYLINDRIVER_LIBRARY` is authoritative and must point at the packaged slice
(`kylindriver.dll`, `libkylindriver.dylib` or `libkylindriver.so`). A path that
does not exist fails hard - there is no pure-Java fallback. When the variable
is unset the loader also checks `-Dkylindriver.library`, the directory of this
jar, `<jar dir>/lib/`, and the `jna.library.path` entries.

```java
StorageClient client = StorageClient.open(new StorageClient.Config("/tmp/kd"));
Pointer provider = client.connect("http://127.0.0.1:9000/", "alice", "app-password");
byte[] payload = client.get(provider, "notes/hello.txt").data;
client.close();
```

`StorageClient` is `AutoCloseable`; `close()` unsubscribes the status callback
and frees the client handle.

## Coverage

`wrappers.json` registers this binding; the shared corpus is executed by
`samples/sample-{win,mac,linux}-java-test`. See
`sample-win-java-test/README.md` for the run harness.
