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
 * <p>Loading is deliberately explicit instead of relying on an environment
 * variable or {@code java.library.path}: the bundled slice is a single file
 * derived from the code source or an explicit call-site path. A wrong explicit
 * path fails hard (the {@code XE-20} contract) and never falls back.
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
        return load(null);
    }

    /** Loads from an explicit call-site path, or fails closed without fallback. */
    public static synchronized String load(String explicitPath) {
        if (abi != null) {
            return loadedPath;
        }
        String mapped = System.mapLibraryName("kylindriver");
        List<String> searched = new ArrayList<>();

        if (explicitPath != null && !explicitPath.isBlank()) {
            File file = new File(explicitPath);
            searched.add(file.getAbsolutePath());
            if (!file.isFile()) {
                throw new LoadFailure(
                    "KylinDriver native library is required but the explicit path "
                        + file.getAbsolutePath() + " is not a file; no fallback is attempted",
                    searched, null);
            }
            return install(file.getAbsolutePath(), searched);
        }

        List<Path> candidates = new ArrayList<>();
        Path beside = codeSourceDirectory();
        if (beside != null) {
            candidates.add(beside.resolve(mapped));
            candidates.add(beside.resolve("lib").resolve(mapped));
            Path build = beside.resolve("..").resolve("..").resolve("build")
                .resolve(platformSlug()).resolve(buildConfig());
            candidates.add(build.resolve("bin").resolve(mapped));
            candidates.add(build.resolve("lib").resolve(mapped));
        }
        for (Path candidate : candidates) {
            searched.add(candidate.toAbsolutePath().toString());
            if (Files.isRegularFile(candidate)) {
                return install(candidate.toAbsolutePath().toString(), searched);
            }
        }
        throw new LoadFailure(
            "KylinDriver native library (" + mapped + ") was not found in the app-owned "
                + "bundle; build it with `python scripts/build.py build` or install the "
                + "packaged app. Searched: " + String.join(", ", searched),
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

    private static String buildConfig() {
        String config = System.getenv("KYLINDRIVER_CONFIG");
        return config == null || config.isBlank() ? "release" : config;
    }

    private static String platformSlug() {
        String os = System.getProperty("os.name", "").toLowerCase();
        String arch = System.getProperty("os.arch", "").toLowerCase();
        String cpu = arch.contains("aarch64") || arch.contains("arm64") ? "arm64" : "x64";
        if (os.contains("win")) return "windows-" + cpu;
        if (os.contains("mac") || os.contains("darwin")) return "darwin-" + cpu;
        return "linux-" + cpu;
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
