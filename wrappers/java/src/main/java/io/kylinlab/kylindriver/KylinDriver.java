package io.kylinlab.kylindriver;

import com.sun.jna.Native;
import com.sun.jna.NativeLibrary;

import java.io.File;
import java.net.URISyntaxException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.util.ArrayList;
import java.util.List;

/**
 * Native library resolution, result codes and diagnostics.
 *
 * <p>Loading is deliberately explicit instead of relying on
 * {@code java.library.path}: the packaged slice is a single file that the host
 * names, so {@code KYLINDRIVER_LIBRARY} is authoritative and a wrong value fails
 * hard (the {@code XE-20} contract). When it points at a file that does not
 * exist there is no fallback on purpose.
 */
public final class KylinDriver {

    static {
        // The C ABI is UTF-8, while JNA defaults to the platform encoding
        // (GBK on a Chinese Windows host, for example). Pin it before JNA's
        // Native class initialises, otherwise non-ASCII paths are rejected.
        System.setProperty("jna.encoding", "UTF-8");
    }

    public static final int ABI_VERSION = 0x0000_0100;

    public static final int KD_OK = 0;
    public static final int KD_E_INVALID_ARG = 1;
    public static final int KD_E_BUFFER_TOO_SMALL = 2;
    public static final int KD_E_NOT_FOUND = 3;
    public static final int KD_E_PROVIDER_UNAVAILABLE = 4;
    public static final int KD_E_AUTH_REQUIRED = 5;
    public static final int KD_E_NETWORK = 6;
    public static final int KD_E_STALE = 7;
    public static final int KD_E_VAULT = 8;
    public static final int KD_E_QUEUE_FULL = 9;
    public static final int KD_E_STORAGE = 10;
    public static final int KD_E_UNSUPPORTED = 11;
    public static final int KD_E_INTERNAL = 12;

    private static final String[] NAMES = {
        "KD_OK",
        "KD_E_INVALID_ARG",
        "KD_E_BUFFER_TOO_SMALL",
        "KD_E_NOT_FOUND",
        "KD_E_PROVIDER_UNAVAILABLE",
        "KD_E_AUTH_REQUIRED",
        "KD_E_NETWORK",
        "KD_E_STALE",
        "KD_E_VAULT",
        "KD_E_QUEUE_FULL",
        "KD_E_STORAGE",
        "KD_E_UNSUPPORTED",
        "KD_E_INTERNAL",
    };

    /** The 24 exported core symbols; the Apple bridge pair is platform-gated. */
    private static final String[] CORE_SYMBOLS = {
        "kd_client_new", "kd_client_free", "kd_provider_count", "kd_provider_info_get",
        "kd_provider_probe", "kd_provider_connect", "kd_provider_disconnect", "kd_provider_free",
        "kd_provider_oauth_start", "kd_provider_oauth_complete",
        "kd_put", "kd_get", "kd_list", "kd_delete", "kd_sync", "kd_queue_stats",
        "kd_vault_enable", "kd_vault_disable", "kd_vault_status",
        "kd_status_subscribe", "kd_status_unsubscribe", "kd_status_last",
        "kd_error_message", "kd_version",
    };

    private static volatile Abi abi;
    private static volatile String loadedPath;

    private KylinDriver() {
    }

    /** A wrong or unusable library path; carries every path that was tried. */
    public static final class LoadFailure extends RuntimeException {
        private final List<String> searched;

        public LoadFailure(String message, List<String> searched, Throwable cause) {
            super(message, cause);
            this.searched = List.copyOf(searched);
        }

        public List<String> searched() {
            return searched;
        }
    }

    public static synchronized Abi abi() {
        if (abi == null) {
            load();
        }
        return abi;
    }

    public static synchronized String loadedPath() {
        if (abi == null) {
            load();
        }
        return loadedPath;
    }

    public static synchronized String load() {
        if (abi != null) {
            return loadedPath;
        }
        String mapped = System.mapLibraryName("kylindriver");
        List<String> searched = new ArrayList<>();

        String fromEnv = System.getenv("KYLINDRIVER_LIBRARY");
        if (fromEnv != null && !fromEnv.isBlank()) {
            File file = new File(fromEnv);
            searched.add(file.getAbsolutePath());
            if (!file.isFile()) {
                throw new LoadFailure(
                    "KylinDriver native library is required but KYLINDRIVER_LIBRARY points at "
                        + file.getAbsolutePath() + ", which is not a file",
                    searched, null);
            }
            return install(file.getAbsolutePath(), searched);
        }

        String fromProperty = System.getProperty("kylindriver.library");
        if (fromProperty != null && !fromProperty.isBlank()) {
            File file = new File(fromProperty);
            searched.add(file.getAbsolutePath());
            if (!file.isFile()) {
                throw new LoadFailure(
                    "KylinDriver native library is required but kylindriver.library points at "
                        + file.getAbsolutePath() + ", which is not a file",
                    searched, null);
            }
            return install(file.getAbsolutePath(), searched);
        }

        List<Path> candidates = new ArrayList<>();
        Path beside = codeSourceDirectory();
        if (beside != null) {
            candidates.add(beside.resolve(mapped));
            candidates.add(beside.resolve("lib").resolve(mapped));
        }
        String jnaPath = System.getProperty("jna.library.path");
        if (jnaPath != null) {
            for (String dir : jnaPath.split(File.pathSeparator)) {
                if (!dir.isBlank()) {
                    candidates.add(Paths.get(dir).resolve(mapped));
                }
            }
        }
        for (Path candidate : candidates) {
            searched.add(candidate.toAbsolutePath().toString());
            if (Files.isRegularFile(candidate)) {
                return install(candidate.toAbsolutePath().toString(), searched);
            }
        }
        throw new LoadFailure(
            "KylinDriver native library is required: set KYLINDRIVER_LIBRARY to the packaged "
                + mapped + " file; searched " + String.join(", ", searched),
            searched, null);
    }

    private static String install(String path, List<String> searched) {
        try {
            NativeLibrary library = NativeLibrary.getInstance(path);
            Abi loaded = Native.load(path, Abi.class);
            // `getFunction` throws on a missing export, so resolving the whole
            // list is the symbol check; the pair is platform-gated and not
            // required on a JVM host.
            for (String symbol : CORE_SYMBOLS) {
                library.getFunction(symbol);
            }
            int version = loaded.kd_version();
            if (version != ABI_VERSION) {
                throw new LoadFailure("KylinDriver ABI is 0x" + Integer.toHexString(version)
                    + ", this wrapper expects 0x" + Integer.toHexString(ABI_VERSION),
                    searched, null);
            }
            abi = loaded;
            loadedPath = path;
            return path;
        } catch (LoadFailure failure) {
            throw failure;
        } catch (RuntimeException | LinkageError error) {
            throw new LoadFailure("failed to load KylinDriver from " + path + ": " + error.getMessage(),
                searched, error);
        }
    }

    private static Path codeSourceDirectory() {
        try {
            Path code = Paths.get(KylinDriver.class.getProtectionDomain().getCodeSource()
                .getLocation().toURI());
            return Files.isDirectory(code) ? code : code.getParent();
        } catch (URISyntaxException | RuntimeException error) {
            return null;
        }
    }

    public static int resolvedCoreSymbols() {
        NativeLibrary library = NativeLibrary.getInstance(loadedPath());
        int resolved = 0;
        for (String symbol : CORE_SYMBOLS) {
            library.getFunction(symbol);
            resolved++;
        }
        return resolved;
    }

    public static String errorName(int code) {
        return code >= 0 && code < NAMES.length ? NAMES[code] : "KD_E_UNKNOWN";
    }

    public static String errorMessage(int code) {
        return abi().kd_error_message(code);
    }

    public static int version() {
        return abi().kd_version();
    }
}
