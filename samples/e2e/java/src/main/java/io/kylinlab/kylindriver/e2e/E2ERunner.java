package io.kylinlab.kylindriver.e2e;

import com.sun.jna.Memory;
import com.sun.jna.Pointer;
import com.sun.jna.ptr.ByteByReference;
import com.sun.jna.ptr.IntByReference;
import com.sun.jna.ptr.PointerByReference;

import io.kylinlab.kylindriver.Abi;
import io.kylinlab.kylindriver.KylinDriver;
import io.kylinlab.kylindriver.StorageClient;

import java.io.IOException;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.security.MessageDigest;
import java.time.ZoneOffset;
import java.time.ZonedDateTime;
import java.time.format.DateTimeFormatter;
import java.util.ArrayList;
import java.util.Base64;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.TreeMap;
import java.util.UUID;
import java.util.concurrent.TimeUnit;

/**
 * The shared Java corpus runner: the 11 op cases plus {@code XE-01} … {@code XE-20}.
 *
 * <p>It mirrors {@code test/e2e/e2e_report.py} and the C/Rust runners: one frozen
 * report document, so {@code test/runners/report.py diff --mode xl01} can prove
 * the Java binding observes exactly what every other language observes.
 *
 * <p>Modes: {@code --self-test} (accepted for the sample contract), {@code --report
 * <path>}, and {@code --probe-missing-library} (the {@code XE-20} child).
 */
public final class E2ERunner {

    public static final String USER = "alice";
    public static final String PASSWORD = "app-password";
    public static final String SCHEMA_VERSION = "1";

    private static final Map<Integer, String> STATUS_KINDS = Map.of(
        0, "idle", 1, "syncing", 2, "progress", 3, "error", 4, "auth_required");

    private final Abi abi = KylinDriver.abi();
    private final String stubUrl;
    private final String controlUrl;
    private final String platform;
    private final String language;
    private final String coreVersion;

    private final List<Map<String, Object>> opCases;
    private final List<Map<String, Object>> e2eCases;
    private final Map<String, Map<String, Object>> opCaseById = new LinkedHashMap<>();
    private final List<String> rootListing;
    private final List<String> notesListing;

    private final Map<String, String> hashes = new TreeMap<>();
    private final Map<String, String> errorCodes = new TreeMap<>();
    private List<String> listOrder = new ArrayList<>();

    public static void main(String[] args) {
        if (contains(args, "--probe-missing-library")) {
            String library = argument(args, "--library");
            if (library == null || library.isBlank()) {
                System.err.println("--library is required for --probe-missing-library");
                System.exit(2);
            }
            try {
                KylinDriver.load(library);
            } catch (KylinDriver.LoadFailure failure) {
                System.err.println(failure.getMessage());
                System.exit(2);
            }
            System.exit(0);
        }
        String reportPath = argument(args, "--report");
        try {
            E2ERunner runner = new E2ERunner();
            Map<String, Object> report = runner.buildReport();
            if (reportPath == null) {
                reportPath = "build/reports/report-" + report.get("platform") + "-"
                    + report.get("language") + ".json";
            }
            Path target = Paths.get(reportPath).toAbsolutePath();
            if (target.getParent() != null) {
                Files.createDirectories(target.getParent());
            }
            Files.writeString(target, Json.write(report), StandardCharsets.UTF_8);
            List<Map<String, Object>> cases = asCaseList(report.get("cases"));
            long failed = cases.stream().filter(entry -> !"pass".equals(entry.get("status"))).count();
            System.out.println("sample " + report.get("language") + ": " + cases.size()
                + " cases, " + failed + " failed -> " + target);
            for (Map<String, Object> entry : cases) {
                if (!"pass".equals(entry.get("status"))) {
                    System.out.println("  " + entry.get("status") + " " + entry.get("id") + ": "
                        + entry.get("detail"));
                }
            }
            System.exit(failed == 0 ? 0 : 1);
        } catch (SetupFailure failure) {
            System.err.println("setup failed: " + failure.getMessage());
            System.exit(2);
        } catch (Throwable failure) {
            System.err.println("setup failed: " + failure);
            failure.printStackTrace(System.err);
            System.exit(2);
        }
    }

    private E2ERunner() throws IOException {
        stubUrl = System.getenv("KYLINDRIVER_E2E_STUB");
        controlUrl = System.getenv("KYLINDRIVER_E2E_CONTROL");
        if (stubUrl == null || stubUrl.isBlank() || controlUrl == null || controlUrl.isBlank()) {
            throw new SetupFailure("KYLINDRIVER_E2E_STUB and KYLINDRIVER_E2E_CONTROL must point at "
                + "`python test/e2e/sample_stub.py --json`");
        }
        if (System.getenv("KYLINDRIVER_CRED_STORE") == null) {
            System.err.println("warning: KYLINDRIVER_CRED_STORE is not memory; the core may use "
                + "the OS credential store");
        }
        String caseList = System.getenv().getOrDefault("KYLINDRIVER_CASE_LIST",
            "test/case_lists/core.json");
        Path corpusPath = Paths.get(caseList);
        if (!Files.isRegularFile(corpusPath)) {
            throw new SetupFailure("case list not found: " + corpusPath.toAbsolutePath());
        }
        Map<String, Object> corpus = Json.map(Json.parse(
            Files.readString(corpusPath, StandardCharsets.UTF_8)));
        opCases = Json.list(corpus.get("cases"));
        e2eCases = Json.list(Json.map(corpus.get("e2e")).get("cases"));
        for (Map<String, Object> entry : opCases) {
            opCaseById.put((String) entry.get("id"), entry);
        }
        rootListing = Json.strings(opCaseById.get("XLANG-LIST-1").get("expected_paths"));
        notesListing = Json.strings(opCaseById.get("XLANG-LIST-2").get("expected_paths"));
        platform = System.getenv().getOrDefault("KYLINDRIVER_PLATFORM", hostPlatform());
        language = System.getenv().getOrDefault("KYLINDRIVER_SAMPLE_LANGUAGE", "java");
        coreVersion = System.getenv().getOrDefault("KYLINDRIVER_CORE_VERSION", "unknown");
    }

    // -- report -------------------------------------------------------------

    private Map<String, Object> buildReport() throws IOException {
        List<Map<String, Object>> cases = new ArrayList<>();
        control("/reset", new byte[0]);

        StorageClient client = newClient("op-corpus");
        Pointer provider = client.connect(stubUrl, USER, PASSWORD);
        try {
            cases.addAll(runOpCorpus(client, provider));
        } finally {
            client.freeProvider(provider);
            client.close();
        }
        for (Map<String, Object> meta : e2eCases) {
            String caseId = (String) meta.get("id");
            control("/reset", new byte[0]);
            try {
                Result result = runE2E(caseId, meta);
                Map<String, Object> entry = new LinkedHashMap<>();
                entry.put("id", caseId);
                entry.put("status", "pass");
                entry.put("detail", result.detail);
                if (result.code != null && !result.code.isEmpty()) {
                    entry.put("code", result.code);
                }
                cases.add(entry);
            } catch (CaseFailure failure) {
                Map<String, Object> entry = new LinkedHashMap<>();
                entry.put("id", caseId);
                entry.put("status", "fail");
                entry.put("detail", failure.getMessage());
                if (failure.code != null && !failure.code.isEmpty()) {
                    entry.put("code", failure.code);
                }
                cases.add(entry);
            } catch (Exception failure) {
                Map<String, Object> entry = new LinkedHashMap<>();
                entry.put("id", caseId);
                entry.put("status", "fail");
                entry.put("detail", failure.getClass().getSimpleName() + ": " + failure.getMessage());
                cases.add(entry);
            }
        }

        Map<String, Object> report = new LinkedHashMap<>();
        report.put("schema", Integer.parseInt(SCHEMA_VERSION));
        report.put("platform", platform);
        report.put("language", language);
        report.put("wrapper_version", "n/a");
        report.put("core_version", coreVersion);
        report.put("abi_version", abi.kd_version());
        report.put("generated_at", ZonedDateTime.now(ZoneOffset.UTC)
            .format(DateTimeFormatter.ofPattern("yyyy-MM-dd'T'HH:mm:ss'Z'")));
        report.put("cases", cases);
        report.put("hashes", new TreeMap<>(hashes));
        report.put("list_order", listOrder);
        report.put("error_codes", new TreeMap<>(errorCodes));
        return report;
    }

    private interface Handler {
        Result run(Map<String, Object> meta) throws IOException;
    }

    private Result runE2E(String caseId, Map<String, Object> meta) throws IOException {
        switch (caseId) {
            case "XE-01": return xe01(meta);
            case "XE-02": return xe02(meta);
            case "XE-03": return xe03(meta);
            case "XE-04": return xe04(meta);
            case "XE-05": return xe05(meta);
            case "XE-06": return storageCase("XLANG-PUT-1", "XLANG-GET-1");
            case "XE-07": return storageCase("XLANG-PUT-2", "XLANG-GET-2");
            case "XE-08": return storageCase("XLANG-PUT-3", "XLANG-PUT-3");
            case "XE-09": return xe09(meta);
            case "XE-10": return xe10(meta);
            case "XE-11": return xe11(meta);
            case "XE-12": return xe12(meta);
            case "XE-13": return xe13(meta);
            case "XE-14": return xe14(meta);
            case "XE-15": return xe15(meta);
            case "XE-16": return xe16(meta);
            case "XE-17": return xe17(meta);
            case "XE-18": return xe18(meta);
            case "XE-19": return xe19(meta);
            case "XE-20": return xe20(meta);
            default: throw new SetupFailure("unknown case id " + caseId);
        }
    }

    // -- op corpus ----------------------------------------------------------

    private List<Map<String, Object>> runOpCorpus(StorageClient client, Pointer provider) {
        List<Map<String, Object>> observations = new ArrayList<>();
        for (Map<String, Object> entry : opCases) {
            observations.add(runOpCase(client, provider, entry));
        }
        return observations;
    }

    private Map<String, Object> runOpCase(StorageClient client, Pointer provider,
                                          Map<String, Object> entry) {
        String id = (String) entry.get("id");
        String op = (String) entry.get("op");
        String path = stringOr(entry.get("path"), "");
        String expectError = (String) entry.get("expect_error");
        byte[] result = null;
        List<String> paths = null;
        try {
            switch (op) {
                case "put": {
                    byte[] payload = payloadOrX(entry);
                    int code = client.put(provider, path, payload);
                    if (code != KylinDriver.KD_OK) {
                        throw new KdFailure(code, "put " + path);
                    }
                    result = payload;
                    break;
                }
                case "get": {
                    StorageClient.GetOutcome outcome = client.get(provider, path);
                    if (outcome.code != KylinDriver.KD_OK) {
                        throw new KdFailure(outcome.code, "get " + path);
                    }
                    result = outcome.data;
                    break;
                }
                case "list": {
                    StorageClient.ListOutcome outcome = client.list(provider, path);
                    if (outcome.code != KylinDriver.KD_OK) {
                        throw new KdFailure(outcome.code, "list " + path);
                    }
                    paths = Json.paths(outcome.json);
                    break;
                }
                case "delete": {
                    int code = client.delete(provider, path);
                    if (code != KylinDriver.KD_OK) {
                        throw new KdFailure(code, "delete " + path);
                    }
                    break;
                }
                default:
                    throw new SetupFailure("unknown op " + op);
            }
        } catch (KdFailure failure) {
            if (expectError == null) {
                throw new CaseFailure("unexpected " + failure.name + " (" + failure.getMessage() + ")");
            }
            if (!expectError.equals(failure.name)) {
                throw new CaseFailure("expected " + expectError + ", got " + failure.name);
            }
            return corpusEntry(id, "typed error matched", failure.name);
        }
        if (expectError != null) {
            throw new CaseFailure("expected " + expectError + ", operation succeeded");
        }
        if ("put".equals(op) || "get".equals(op)) {
            String digest = sha256(result);
            if ("get".equals(op) && entry.get("sha256") != null
                    && !String.valueOf(entry.get("sha256")).equals(digest)) {
                throw new CaseFailure("sha256 " + digest + " != " + entry.get("sha256"));
            }
            hashes.put(path, digest);
        } else if ("list".equals(op)) {
            if (entry.get("expected_paths") != null
                    && !Json.strings(entry.get("expected_paths")).equals(paths)) {
                throw new CaseFailure("paths " + paths + " != " + entry.get("expected_paths"));
            }
            if (path.isEmpty()) {
                listOrder = new ArrayList<>(paths == null ? List.of() : paths);
            }
        }
        return corpusEntry(id, "operation matched the corpus", null);
    }

    /**
     * One report case entry, shaped exactly like `report.corpus_fragment`: the
     * corpus observation itself is folded into `hashes` / `list_order` above,
     * so only the pass/typed-error verdict belongs in the case list.
     */
    private static Map<String, Object> corpusEntry(String id, String detail, String code) {
        Map<String, Object> caseEntry = new LinkedHashMap<>();
        caseEntry.put("id", id);
        caseEntry.put("status", "pass");
        caseEntry.put("detail", detail);
        if (code != null) {
            caseEntry.put("code", code);
        }
        return caseEntry;
    }

    // -- XE cases -----------------------------------------------------------

    private Result xe01(Map<String, Object> meta) {
        int version = abi.kd_version();
        long wanted = Json.asLong(Json.map(meta.get("expect")).get("abi_version"));
        if (version != wanted) {
            throw new CaseFailure(String.format("kd_version is 0x%08x, expected 0x%08x",
                version, (int) wanted));
        }
        int symbols = KylinDriver.resolvedCoreSymbols();
        Map<String, String> messages = new LinkedHashMap<>();
        for (int code = 0; code <= 12; code++) {
            String message = abi.kd_error_message(code);
            if (message == null || message.isEmpty()) {
                throw new CaseFailure("kd_error_message(" + code + ") is empty");
            }
            messages.put(KylinDriver.errorName(code), message);
        }
        errorCodes.putAll(messages);
        return new Result("abi 0x" + String.format("%08x", version) + ", " + symbols
            + " symbols, 13 error texts", "KD_OK");
    }

    private Result xe02(Map<String, Object> meta) throws IOException {
        Path directory = scratch("xe02");
        StorageClient client = StorageClient.open(new StorageClient.Config(directory.toString()));
        if (!Files.isDirectory(directory)) {
            throw new CaseFailure("kd_client_new did not create the data dir");
        }
        client.close();
        abi.kd_client_free(null);
        PointerByReference out = new PointerByReference();
        expectCode(abi.kd_client_new(null, out), KylinDriver.KD_E_INVALID_ARG, "kd_client_new(null)");
        return new Result("create/free ok; null config typed; null free safe", "KD_OK");
    }

    private Result xe03(Map<String, Object> meta) throws IOException {
        StorageClient client = newClient("xe03");
        try {
            int count = client.providerCount();
            Map<String, Object> expect = Json.map(meta.get("expect"));
            long wanted = Json.asLong(expect.get("provider_count"));
            if (count != wanted) {
                throw new CaseFailure("kd_provider_count is " + count + ", expected " + wanted);
            }
            List<String> kinds = new ArrayList<>();
            for (int index = 0; index < count; index++) {
                Abi.ProviderInfo info = client.providerInfo(index);
                if (info.kindText().isEmpty() || info.labelText().isEmpty()
                        || info.displayNameText().isEmpty()) {
                    throw new CaseFailure("provider " + index + " has an empty kind/label/display name");
                }
                kinds.add(info.kindText());
                if (info.kindText().equals("webdav") && !info.isAvailable()) {
                    throw new CaseFailure("webdav is compiled in but reported unavailable");
                }
            }
            List<String> required = Json.strings(expect.get("available"));
            for (String kind : required) {
                if (!kinds.contains(kind)) {
                    throw new CaseFailure("required provider '" + kind + "' is missing from " + kinds);
                }
            }
            List<String> sorted = new ArrayList<>(kinds);
            sorted.sort(String::compareTo);
            return new Result(count + " providers: " + sorted, "KD_OK");
        } finally {
            client.close();
        }
    }

    private Result xe04(Map<String, Object> meta) throws IOException {
        StorageClient client = newClient("xe04");
        try {
            Abi.ProbeResult probe = new Abi.ProbeResult();
            probe.write();
            expectCode(abi.kd_provider_probe(client.pointer(), "webdav", probe),
                KylinDriver.KD_OK, "kd_provider_probe('webdav')");
            probe.read();
            if (!probe.isAvailable()) {
                throw new CaseFailure("webdav probe reported unavailable: " + probe.detailText());
            }
            Abi.ProbeResult unknown = new Abi.ProbeResult();
            unknown.write();
            int code = abi.kd_provider_probe(client.pointer(), "not-a-provider", unknown);
            List<String> typed = Json.strings(Json.map(meta.get("expect")).get("typed_errors"));
            if (!typed.contains(KylinDriver.errorName(code))) {
                throw new CaseFailure("unknown provider returned " + KylinDriver.errorName(code)
                    + ", expected one of " + typed);
            }
            return new Result("webdav available; unknown kind -> " + KylinDriver.errorName(code),
                "KD_OK");
        } finally {
            client.close();
        }
    }

    private Result xe05(Map<String, Object> meta) throws IOException {
        StorageClient client = newClient("xe05");
        Pointer provider = null;
        try {
            provider = client.connect(stubUrl, USER, PASSWORD);
            expectCode(client.disconnect(provider), KylinDriver.KD_OK, "kd_provider_disconnect");
            provider = null;

            StorageClient.ConnectOutcome wrong = client.connectRaw("webdav", "webdav", stubUrl,
                USER, "wrong-password");
            String expected = String.valueOf(Json.map(meta.get("expect")).get("error"));
            if (expected == null || !expected.equals(KylinDriver.errorName(wrong.code))) {
                throw new CaseFailure("wrong credentials returned "
                    + KylinDriver.errorName(wrong.code) + ", expected " + expected);
            }
            if (wrong.provider != null) {
                client.freeProvider(wrong.provider);
            }
            if (remoteBytes("notes/hello.txt") != null) {
                throw new CaseFailure("wrong credentials still wrote to the provider");
            }
            provider = client.connect(stubUrl, USER, PASSWORD);
            return new Result("verified connect/disconnect ok; wrong password typed; nothing persisted",
                "KD_OK");
        } finally {
            if (provider != null) {
                client.freeProvider(provider);
            }
            client.close();
        }
    }

    private Result storageCase(String putRef, String shaRef) throws IOException {
        StorageClient client = newClient("storage-" + putRef.toLowerCase());
        Pointer provider = null;
        try {
            provider = client.connect(stubUrl, USER, PASSWORD);
            Map<String, Object> entry = opCaseById.get(shaRef);
            String path = putAndHash(client, provider, putRef);
            StorageClient.GetOutcome got = client.get(provider, path);
            expectCode(got.code, KylinDriver.KD_OK, "get " + path);
            if (!java.util.Arrays.equals(got.data, payload(putRef))) {
                throw new CaseFailure("roundtrip bytes differ for " + path);
            }
            long size = Json.asLong(opCaseById.get(putRef).get("size"));
            if (got.outLen != size) {
                throw new CaseFailure("get reported " + got.outLen + " bytes, expected " + size);
            }
            if (!sha256(got.data).equals(entry.get("sha256"))) {
                throw new CaseFailure("sha256 mismatch for " + path);
            }
            if (!java.util.Arrays.equals(remoteBytes(path), payload(putRef))) {
                throw new CaseFailure("provider did not store " + path + " byte-identically");
            }
            return new Result(path + ": " + got.outLen + " bytes, sha256 ok", "KD_OK");
        } finally {
            if (provider != null) {
                client.freeProvider(provider);
            }
            client.close();
        }
    }

    private Result xe09(Map<String, Object> meta) throws IOException {
        StorageClient client = newClient("xe09");
        Pointer provider = null;
        try {
            provider = client.connect(stubUrl, USER, PASSWORD);
            Map<String, Object> entry = opCaseById.get("XLANG-PUT-1");
            int size = (int) Json.asLong(entry.get("size"));
            putAndHash(client, provider, "XLANG-PUT-1");
            String path = (String) entry.get("path");

            StorageClient.GetOutcome probe = client.getRaw(provider, path, 0);
            if (probe.code != KylinDriver.KD_E_BUFFER_TOO_SMALL || probe.outLen != size
                    || probe.data != null) {
                throw new CaseFailure("cap 0 returned " + KylinDriver.errorName(probe.code) + "/"
                    + probe.outLen + " bytes, expected BUFFER_TOO_SMALL/" + size + " and no payload");
            }
            StorageClient.GetOutcome exact = client.getRaw(provider, path, size);
            if (exact.code != KylinDriver.KD_OK || exact.data.length != size) {
                throw new CaseFailure("exact-capacity read failed");
            }
            StorageClient.GetOutcome padded = client.getRaw(provider, path, size + 8);
            if (padded.code != KylinDriver.KD_OK
                    || !java.util.Arrays.equals(padded.data, payload("XLANG-PUT-1"))) {
                throw new CaseFailure("padded-capacity read was not byte-identical");
            }
            StorageClient.GetOutcome shortBuffer = client.getRaw(provider, path, size - 1);
            if (shortBuffer.code != KylinDriver.KD_E_BUFFER_TOO_SMALL || shortBuffer.data != null
                    || shortBuffer.outLen != size) {
                throw new CaseFailure("a short buffer truncated silently instead of returning "
                    + "BUFFER_TOO_SMALL");
            }
            return new Result("cap 0/" + size + "/" + (size + 8) + "/" + (size - 1)
                + " all behaved", "KD_OK");
        } finally {
            if (provider != null) {
                client.freeProvider(provider);
            }
            client.close();
        }
    }

    private Result xe10(Map<String, Object> meta) throws IOException {
        StorageClient client = newClient("xe10");
        Pointer provider = null;
        try {
            provider = client.connect(stubUrl, USER, PASSWORD);
            for (String caseId : List.of("XLANG-PUT-1", "XLANG-PUT-2", "XLANG-PUT-3")) {
                putAndHash(client, provider, caseId);
            }
            List<String> paths = listPaths(client, provider, "");
            if (!paths.equals(rootListing)) {
                throw new CaseFailure("root listing is " + paths + ", expected " + rootListing);
            }
            List<String> notes = listPaths(client, provider, "notes");
            if (!notes.equals(notesListing)) {
                throw new CaseFailure("notes listing is " + notes + ", expected " + notesListing);
            }
            listOrder = new ArrayList<>(rootListing);
            return new Result("root " + rootListing + "; notes " + notesListing, "KD_OK");
        } finally {
            if (provider != null) {
                client.freeProvider(provider);
            }
            client.close();
        }
    }

    private Result xe11(Map<String, Object> meta) throws IOException {
        StorageClient client = newClient("xe11");
        Pointer provider = null;
        try {
            provider = client.connect(stubUrl, USER, PASSWORD);
            String blob = (String) opCaseById.get("XLANG-DELETE-1").get("path");
            String missing = (String) opCaseById.get("XLANG-ERR-1").get("path");
            for (String caseId : List.of("XLANG-PUT-1", "XLANG-PUT-2", "XLANG-PUT-3")) {
                putAndHash(client, provider, caseId);
            }
            expectCode(client.delete(provider, blob), KylinDriver.KD_OK, "delete " + blob);
            waitFor("remote delete " + blob, () -> remoteBytes(blob) == null);
            if (client.get(provider, blob).code != KylinDriver.KD_E_NOT_FOUND) {
                throw new CaseFailure("get after delete did not return KD_E_NOT_FOUND");
            }
            if (client.get(provider, missing).code != KylinDriver.KD_E_NOT_FOUND) {
                throw new CaseFailure("get missing did not return KD_E_NOT_FOUND");
            }
            if (listPaths(client, provider, "").contains(blob)) {
                throw new CaseFailure("deleted object is still listed");
            }
            return new Result("delete ok; post-delete and missing reads NOT_FOUND; list clean",
                "KD_E_NOT_FOUND");
        } finally {
            if (provider != null) {
                client.freeProvider(provider);
            }
            client.close();
        }
    }

    private Result xe12(Map<String, Object> meta) throws IOException {
        StorageClient client = newClient("xe12");
        Pointer provider = null;
        try {
            provider = client.connect(stubUrl, USER, PASSWORD);
            String traversal = (String) opCaseById.get("XLANG-ERR-2").get("path");
            String emptyPath = (String) opCaseById.get("XLANG-ERR-3").get("path");

            expectCode(client.put(provider, traversal, new byte[] { 'x' }),
                KylinDriver.KD_E_INVALID_ARG, "put traversal");
            expectCode(client.get(provider, emptyPath).code, KylinDriver.KD_E_INVALID_ARG,
                "get empty path");
            expectCode(client.getNullOut(provider, "notes/hello.txt"), KylinDriver.KD_E_INVALID_ARG,
                "get with a null out buffer");
            Memory one = new Memory(1);
            one.write(0, new byte[] { 'x' }, 0, 1);
            expectCode(abi.kd_put(null, provider, "notes/hello.txt", one, 1),
                KylinDriver.KD_E_INVALID_ARG, "put with a null client");

            String path = putAndHash(client, provider, "XLANG-PUT-1");
            StorageClient.GetOutcome got = client.get(provider, path);
            expectCode(got.code, KylinDriver.KD_OK, "client reuse after typed errors");
            if (!java.util.Arrays.equals(got.data, payload("XLANG-PUT-1"))) {
                throw new CaseFailure("client reuse returned the wrong bytes");
            }
            return new Result("traversal/empty/null out/null client typed; client still usable",
                "KD_E_INVALID_ARG");
        } finally {
            if (provider != null) {
                client.freeProvider(provider);
            }
            client.close();
        }
    }

    private Result xe13(Map<String, Object> meta) throws IOException {
        StorageClient client = newClient("xe13");
        Pointer provider = null;
        try {
            provider = client.connect(stubUrl, USER, PASSWORD);
            control("/offline", new byte[0]);
            Map<String, Object> entry = opCaseById.get("XLANG-PUT-1");
            byte[] data = payload("XLANG-PUT-1");
            expectCode(client.put(provider, (String) entry.get("path"), data), KylinDriver.KD_OK,
                "offline put (queued)");
            StorageClient.QueueStats stats = client.queueStats();
            expectCode(stats.code, KylinDriver.KD_OK, "kd_queue_stats after offline put");
            long minPending = Json.asLong(Json.map(meta.get("expect")).get("min_pending"));
            if (stats.pending < minPending) {
                throw new CaseFailure("offline put queued " + stats.pending
                    + " writes, expected >=" + minPending);
            }
            control("/online", new byte[0]);
            expectCode(client.sync(provider, true), KylinDriver.KD_OK, "kd_sync after reconnect");
            waitFor("queue drain", () -> client.queueStats().pending == 0);
            if (!java.util.Arrays.equals(remoteBytes((String) entry.get("path")), data)) {
                throw new CaseFailure("queued write never reached the provider");
            }
            hashes.put((String) entry.get("path"), sha256(data));
            return new Result("queued " + stats.pending + " while offline; flushed after reconnect",
                "KD_OK");
        } finally {
            if (provider != null) {
                client.freeProvider(provider);
            }
            client.close();
        }
    }

    private Result xe14(Map<String, Object> meta) throws IOException {
        StorageClient client = newClient("xe14");
        Pointer provider = null;
        try {
            provider = client.connect(stubUrl, USER, PASSWORD);
            if (client.statusLast().code != KylinDriver.KD_E_NOT_FOUND) {
                throw new CaseFailure("status_last before events did not return NOT_FOUND");
            }
            expectCode(client.statusSubscribe(), KylinDriver.KD_OK, "kd_status_subscribe");
            Map<String, Object> entry = opCaseById.get("XLANG-PUT-1");
            expectCode(client.put(provider, (String) entry.get("path"), payload("XLANG-PUT-1")),
                KylinDriver.KD_OK, "put");
            expectCode(client.sync(provider), KylinDriver.KD_OK, "kd_sync");
            waitFor("status events", () -> client.events().size() > 0);

            List<String> expected = Json.strings(Json.map(meta.get("expect")).get("event_kinds"));
            boolean matched = false;
            for (StorageClient.StatusSnapshot event : client.events()) {
                if (expected.contains(STATUS_KINDS.getOrDefault(event.kind, "unknown"))) {
                    matched = true;
                    break;
                }
            }
            if (!matched) {
                throw new CaseFailure("sync emitted no expected status kind " + expected);
            }
            StorageClient.StatusOutcome last = client.statusLast();
            expectCode(last.code, KylinDriver.KD_OK, "kd_status_last after events");
            if (last.event == null
                    || !expected.contains(STATUS_KINDS.getOrDefault(last.event.kind, "unknown"))) {
                throw new CaseFailure("kd_status_last did not retain a sync lifecycle event");
            }
            expectCode(client.statusUnsubscribe(), KylinDriver.KD_OK, "kd_status_unsubscribe");
            int delivered = client.events().size();
            expectCode(client.sync(provider), KylinDriver.KD_OK, "kd_sync after unsubscribe");
            sleep(500);
            if (client.events().size() != delivered) {
                throw new CaseFailure("events were delivered after unsubscribe");
            }
            return new Result("unsubscribe stopped delivery at " + delivered, "KD_OK");
        } finally {
            if (provider != null) {
                client.freeProvider(provider);
            }
            client.close();
        }
    }

    private Result xe15(Map<String, Object> meta) throws IOException {
        StorageClient client = newClient("xe15");
        Pointer provider = null;
        try {
            provider = client.connect(stubUrl, USER, PASSWORD);
            StorageClient.VaultStatus before = client.vaultStatus(provider);
            expectCode(before.code, KylinDriver.KD_OK, "kd_vault_status before enable");
            if (before.enabled) {
                throw new CaseFailure("vault reported enabled before enable");
            }
            expectCode(client.vaultEnable(provider, PASSWORD), KylinDriver.KD_OK, "kd_vault_enable");
            StorageClient.VaultStatus after = client.vaultStatus(provider);
            expectCode(after.code, KylinDriver.KD_OK, "kd_vault_status after enable");
            if (!after.enabled) {
                throw new CaseFailure("vault did not report enabled");
            }

            Map<String, Object> entry = opCaseById.get("XLANG-PUT-1");
            String path = (String) entry.get("path");
            byte[] data = payload("XLANG-PUT-1");
            expectCode(client.put(provider, path, data), KylinDriver.KD_OK, "put under vault");
            expectCode(client.sync(provider), KylinDriver.KD_OK, "kd_sync under vault");
            waitFor("sealed upload", () -> remoteBytes(path) != null);
            byte[] remote = remoteBytes(path);
            if (remote == null || java.util.Arrays.equals(remote, data)
                    || new String(remote, StandardCharsets.UTF_8).contains("KylinDriver")) {
                throw new CaseFailure("remote bytes are plaintext while the vault is enabled");
            }

            StorageClient.GetOutcome got = client.get(provider, path);
            expectCode(got.code, KylinDriver.KD_OK, "get under vault");
            if (!java.util.Arrays.equals(got.data, data)) {
                throw new CaseFailure("vault roundtrip bytes differ");
            }
            hashes.put(path, sha256(got.data));

            expectCode(client.vaultDisable(provider, PASSWORD), KylinDriver.KD_OK,
                "kd_vault_disable");
            if (client.vaultStatus(provider).enabled) {
                throw new CaseFailure("vault still reports enabled after disable");
            }
            syncUntil(client, provider, "plaintext upload after disable",
                () -> java.util.Arrays.equals(remoteBytes(path), data));
            return new Result("ciphertext " + remote.length + " bytes, roundtrip exact, disable "
                + "restored plaintext", "KD_OK");
        } finally {
            if (provider != null) {
                client.freeProvider(provider);
            }
            client.close();
        }
    }

    private Result xe16(Map<String, Object> meta) throws IOException {
        String path = "shared/notes.md";
        byte[] firstData = "alpha".getBytes(StandardCharsets.UTF_8);
        byte[] secondData = "beta".getBytes(StandardCharsets.UTF_8);
        byte[] thirdData = "gamma".getBytes(StandardCharsets.UTF_8);
        StorageClient first = newClient("xe16-a");
        StorageClient second = newClient("xe16-b");
        Pointer providerA = null;
        Pointer providerB = null;
        try {
            Pointer a = first.connect(stubUrl, USER, PASSWORD);
            providerA = a;
            Pointer b = second.connect(stubUrl, USER, PASSWORD);
            providerB = b;

            expectCode(first.put(a, path, firstData), KylinDriver.KD_OK, "A put");
            syncUntil(first, a, "A's upload",
                () -> java.util.Arrays.equals(remoteBytes(path), firstData));
            expectCode(second.put(b, path, secondData), KylinDriver.KD_OK, "B put");
            syncUntil(second, b, "B's upload",
                () -> java.util.Arrays.equals(remoteBytes(path), secondData));
            syncUntil(first, a, "A pull", () -> java.util.Arrays.equals(
                first.get(a, path).data, secondData));

            expectCode(first.put(a, path, thirdData), KylinDriver.KD_OK, "A put 2");
            syncUntil(first, a, "A's second upload",
                () -> java.util.Arrays.equals(remoteBytes(path), thirdData));
            syncUntil(second, b, "B pull", () -> java.util.Arrays.equals(
                second.get(b, path).data, thirdData));
            hashes.put(path, sha256(thirdData));
            return new Result("newer marker won in both directions", "KD_OK");
        } finally {
            if (providerA != null) {
                first.freeProvider(providerA);
            }
            if (providerB != null) {
                second.freeProvider(providerB);
            }
            first.close();
            second.close();
        }
    }

    private Result xe17(Map<String, Object> meta) throws IOException {
        Path directory = scratch("xe17");
        String path = (String) opCaseById.get("XLANG-PUT-1").get("path");
        String queuedPath = "notes/queued.txt";
        byte[] data = payload("XLANG-PUT-1");
        byte[] queued = "queued after restart\n".getBytes(StandardCharsets.UTF_8);
        List<Pointer> providers = new ArrayList<>();
        StorageClient third = null;
        try {
            StorageClient first = StorageClient.open(
                new StorageClient.Config(directory.toString()));
            Pointer firstProvider = connectStub(first, "initial connect");
            providers.add(firstProvider);
            expectCode(first.put(firstProvider, path, data), KylinDriver.KD_OK, "initial put");
            syncUntil(first, firstProvider, "initial sync",
                () -> java.util.Arrays.equals(remoteBytes(path), data));
            first.close();

            control("/offline", new byte[0]);
            StorageClient second = StorageClient.open(
                new StorageClient.Config(directory.toString()));
            Pointer secondProvider = connectStub(second, "reconnect while offline");
            providers.add(secondProvider);
            StorageClient.GetOutcome got = second.get(secondProvider, path);
            expectCode(got.code, KylinDriver.KD_OK, "offline read after restart");
            if (!java.util.Arrays.equals(got.data, data)) {
                throw new CaseFailure("offline read after restart did not return the synced bytes");
            }
            expectCode(second.put(secondProvider, queuedPath, queued), KylinDriver.KD_OK,
                "offline put after restart");
            if (second.queueStats().pending < 1) {
                throw new CaseFailure("offline put after restart did not queue");
            }
            second.close();

            control("/online", new byte[0]);
            StorageClient thirdClient = StorageClient.open(
                new StorageClient.Config(directory.toString()));
            third = thirdClient;
            Pointer thirdProvider = connectStub(thirdClient, "reconnect after recovery");
            providers.add(thirdProvider);
            syncUntil(thirdClient, thirdProvider, "queue drain after restart",
                () -> thirdClient.queueStats().pending == 0
                    && java.util.Arrays.equals(remoteBytes(queuedPath), queued));
            hashes.put(queuedPath, sha256(queued));
            return new Result("offline read exact; queued write survived restart and flushed",
                "KD_OK");
        } finally {
            // Like the reference runner, provider handles stay valid until the
            // end; a client is only closed when its phase is finished.
            for (Pointer provider : providers) {
                abi.kd_provider_free(provider);
            }
            if (third != null) {
                third.close();
            }
        }
    }

    private Pointer connectStub(StorageClient client, String stage) {
        try {
            return client.connect(stubUrl, USER, PASSWORD);
        } catch (StorageClient.KylinDriverException failure) {
            throw new CaseFailure(stage + ": " + failure.getMessage());
        }
    }

    private Result xe18(Map<String, Object> meta) throws IOException {
        StorageClient client = newClient("xe18");
        try {
            Pointer handle = client.connect(stubUrl, USER, PASSWORD);
            expectCode(client.disconnect(handle), KylinDriver.KD_OK, "kd_provider_disconnect");
            Pointer fresh = client.connect(stubUrl, USER, PASSWORD);
            client.freeProvider(fresh);
            client.freeProvider(null);
            int count = client.providerCount();
            long wanted = Json.asLong(
                Json.map(e2eCaseById("XE-03").get("expect")).get("provider_count"));
            if (count != wanted) {
                throw new CaseFailure("provider registry count changed after handle free");
            }
            return new Result("disconnect + fresh-free + free(null) safe; client alive", "KD_OK");
        } finally {
            client.close();
        }
    }

    private Result xe19(Map<String, Object> meta) throws IOException {
        Map<String, String> messages = new LinkedHashMap<>();
        for (Long code : Json.longs(Json.map(meta.get("expect")).get("codes"))) {
            String first = abi.kd_error_message((int) (long) code);
            String second = abi.kd_error_message((int) (long) code);
            if (first == null || first.isEmpty()) {
                throw new CaseFailure("kd_error_message(" + code + ") is empty");
            }
            if (!first.equals(second)) {
                throw new CaseFailure("kd_error_message(" + code + ") is not stable");
            }
            messages.put(KylinDriver.errorName((int) (long) code), first);
        }
        abi.kd_error_message(99);
        errorCodes.putAll(messages);
        return new Result(messages.size() + " stable texts; unknown code survived", "KD_OK");
    }

    private Result xe20(Map<String, Object> meta) throws IOException {
        Path hidden = scratch("xe20").resolve("libkylindriver-not-there");
        String javaBin = Paths.get(System.getProperty("java.home"), "bin",
            System.getProperty("os.name").toLowerCase().contains("win") ? "java.exe" : "java")
            .toString();
        ProcessBuilder builder = new ProcessBuilder(javaBin, "-cp",
            System.getProperty("java.class.path"), E2ERunner.class.getName(),
            "--probe-missing-library", "--library", hidden.toString());
        Process process = builder.start();
        String stderr;
        try {
            stderr = new String(process.getErrorStream().readAllBytes(), StandardCharsets.UTF_8);
            process.getInputStream().readAllBytes();
            if (!process.waitFor(120, TimeUnit.SECONDS)) {
                process.destroyForcibly();
                throw new CaseFailure("the missing-library child did not exit");
            }
        } catch (InterruptedException interrupted) {
            Thread.currentThread().interrupt();
            throw new CaseFailure("interrupted while waiting for the missing-library child");
        }
        long wanted = Json.asLong(Json.map(meta.get("expect")).get("exit_code"));
        if (process.exitValue() != wanted) {
            throw new CaseFailure("hiding the library exited " + process.exitValue()
                + ", expected " + wanted + ": " + stderr.strip());
        }
        if (!stderr.contains(hidden.toString())) {
            throw new CaseFailure("the failure message did not name the library it looked for");
        }
        if (Files.isDirectory(hidden.getParent())) {
            try (var stream = Files.list(hidden.getParent())) {
                if (stream.findAny().isPresent()) {
                    throw new CaseFailure("a missing-library process still wrote content");
                }
            }
        }
        return new Result("exit " + wanted + "; message names the hidden path", "KD_OK");
    }

    // -- helpers -------------------------------------------------------------

    private StorageClient newClient(String name) throws IOException {
        Path directory = scratch(name);
        return StorageClient.open(new StorageClient.Config(directory.toString()));
    }

    private static Path scratch(String name) throws IOException {
        Path base = Paths.get(System.getProperty("java.io.tmpdir"), "KylinDriver", "e2e-report",
            name + "-" + ProcessHandle.current().pid() + "-"
                + UUID.randomUUID().toString().substring(0, 8));
        Files.createDirectories(base);
        return base;
    }

    private Map<String, Object> e2eCaseById(String id) {
        for (Map<String, Object> entry : e2eCases) {
            if (id.equals(entry.get("id"))) {
                return entry;
            }
        }
        throw new SetupFailure("case " + id + " missing from the corpus");
    }

    private byte[] payload(String caseId) {
        return payloadOrX(opCaseById.get(caseId));
    }

    private static byte[] payloadOrX(Map<String, Object> entry) {
        String utf8 = (String) entry.get("payload_utf8");
        if (utf8 != null) {
            return utf8.getBytes(StandardCharsets.UTF_8);
        }
        String base64 = (String) entry.get("payload_base64");
        if (base64 != null) {
            return Base64.getDecoder().decode(base64);
        }
        return new byte[] { 'x' };
    }

    private String putAndHash(StorageClient client, Pointer provider, String caseId) {
        Map<String, Object> entry = opCaseById.get(caseId);
        byte[] data = payload(caseId);
        String path = (String) entry.get("path");
        expectCode(client.put(provider, path, data), KylinDriver.KD_OK, "put " + path);
        waitFor("remote " + path, () -> java.util.Arrays.equals(remoteBytes(path), data));
        hashes.put(path, sha256(data));
        return path;
    }

    private List<String> listPaths(StorageClient client, Pointer provider, String prefix) {
        StorageClient.ListOutcome outcome = client.list(provider, prefix);
        expectCode(outcome.code, KylinDriver.KD_OK, "kd_list('" + prefix + "')");
        return Json.paths(outcome.json);
    }

    private static void expectCode(int code, int wanted, String what) {
        if (code != wanted) {
            throw new CaseFailure(what + ": expected " + KylinDriver.errorName(wanted)
                + ", got " + KylinDriver.errorName(code));
        }
    }

    private static void waitFor(String what, CheckedCondition condition) {
        waitFor(what, condition, 20_000);
    }

    private static void waitFor(String what, CheckedCondition condition, long timeoutMs) {
        long deadline = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(timeoutMs);
        while (System.nanoTime() < deadline) {
            if (condition.holds()) {
                return;
            }
            sleep(200);
        }
        throw new CaseFailure("timed out waiting for " + what);
    }

    private void syncUntil(StorageClient client, Pointer provider, String what,
                           CheckedCondition condition) {
        long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(30);
        while (System.nanoTime() < deadline) {
            expectCode(client.sync(provider), KylinDriver.KD_OK, "kd_sync");
            if (condition.holds()) {
                return;
            }
            sleep(200);
        }
        throw new CaseFailure("timed out waiting for " + what);
    }

    private interface CheckedCondition {
        boolean holds();
    }

    private byte[] remoteBytes(String path) {
        Map<String, Object> response = controlRaw("/bytes", path.getBytes(StandardCharsets.UTF_8));
        int status = (Integer) response.get("status");
        if (status == 404) {
            return null;
        }
        if (status != 200) {
            throw new CaseFailure("control /bytes returned " + status);
        }
        return (byte[]) response.get("body");
    }

    private void control(String route, byte[] body) {
        Map<String, Object> response = controlRaw(route, body);
        int status = (Integer) response.get("status");
        if (status != 200) {
            throw new CaseFailure("control " + route + " returned " + status);
        }
    }

    private Map<String, Object> controlRaw(String route, byte[] body) {
        try {
            HttpURLConnection connection = (HttpURLConnection) new URL(controlUrl + route)
                .openConnection();
            connection.setRequestMethod("POST");
            connection.setDoOutput(true);
            connection.setRequestProperty("Content-Type", "application/octet-stream");
            connection.setRequestProperty("Content-Length", Integer.toString(body.length));
            try (OutputStream stream = connection.getOutputStream()) {
                stream.write(body);
            }
            int status = connection.getResponseCode();
            byte[] response;
            if (status >= 400) {
                try (var stream = connection.getErrorStream()) {
                    response = stream == null ? new byte[0] : stream.readAllBytes();
                }
            } else {
                try (var stream = connection.getInputStream()) {
                    response = stream.readAllBytes();
                }
            }
            Map<String, Object> result = new LinkedHashMap<>();
            result.put("status", status);
            result.put("body", response);
            return result;
        } catch (IOException failure) {
            throw new CaseFailure("control " + route + " failed: " + failure.getMessage());
        }
    }

    private static String sha256(byte[] data) {
        try {
            return java.util.HexFormat.of().formatHex(MessageDigest.getInstance("SHA-256").digest(data));
        } catch (java.security.NoSuchAlgorithmException error) {
            throw new IllegalStateException(error);
        }
    }

    private static void sleep(long millis) {
        try {
            Thread.sleep(millis);
        } catch (InterruptedException interrupted) {
            Thread.currentThread().interrupt();
            throw new CaseFailure("interrupted");
        }
    }

    private static String hostPlatform() {
        String os = System.getProperty("os.name").toLowerCase();
        String arch = System.getProperty("os.arch").toLowerCase();
        String name = os.contains("win") ? "windows" : os.contains("mac") ? "darwin" : "linux";
        String bits = arch.contains("aarch64") || arch.contains("arm64") ? "arm64" : "x64";
        return name + "-" + bits;
    }

    private static boolean contains(String[] args, String needle) {
        for (String arg : args) {
            if (needle.equals(arg)) {
                return true;
            }
        }
        return false;
    }

    private static String argument(String[] args, String name) {
        for (int index = 0; index < args.length - 1; index++) {
            if (name.equals(args[index])) {
                return args[index + 1];
            }
        }
        return null;
    }

    private static String stringOr(Object value, String fallback) {
        return value == null ? fallback : String.valueOf(value);
    }

    private static List<Map<String, Object>> asCaseList(Object value) {
        return Json.list(value);
    }

    // -- minimal JSON --------------------------------------------------------

    /** A dependency-free JSON reader/writer: the repo ships no JSON library. */
    static final class Json {

        private final String source;
        private int index;

        private Json(String source) {
            this.source = source;
        }

        static Object parse(String text) {
            Json reader = new Json(text);
            Object value = reader.value();
            reader.whitespace();
            if (reader.index < reader.source.length()) {
                throw new IllegalArgumentException("trailing JSON at offset " + reader.index);
            }
            return value;
        }

        static Map<String, Object> map(Object value) {
            if (value == null) {
                return Map.of();
            }
            if (value instanceof Map<?, ?> raw) {
                Map<String, Object> result = new LinkedHashMap<>();
                for (Map.Entry<?, ?> entry : raw.entrySet()) {
                    result.put(String.valueOf(entry.getKey()), entry.getValue());
                }
                return result;
            }
            throw new IllegalArgumentException("expected a JSON object, got " + value);
        }

        static List<Map<String, Object>> list(Object value) {
            if (value instanceof List<?> raw) {
                List<Map<String, Object>> result = new ArrayList<>();
                for (Object item : raw) {
                    result.add(map(item));
                }
                return result;
            }
            throw new IllegalArgumentException("expected a JSON array, got " + value);
        }

        static List<String> strings(Object value) {
            if (value instanceof List<?> raw) {
                List<String> result = new ArrayList<>();
                for (Object item : raw) {
                    result.add(String.valueOf(item));
                }
                return result;
            }
            throw new IllegalArgumentException("expected a JSON array, got " + value);
        }

        static List<Long> longs(Object value) {
            if (value instanceof List<?> raw) {
                List<Long> result = new ArrayList<>();
                for (Object item : raw) {
                    result.add(asLong(item));
                }
                return result;
            }
            throw new IllegalArgumentException("expected a JSON array, got " + value);
        }

        /** {@code kd_list} emits {@code {"items":[{"path":...}], "next":...}}. */
        static List<String> paths(String json) {
            if (json == null || json.isBlank()) {
                return new ArrayList<>();
            }
            Map<String, Object> root = map(parse(json));
            List<String> result = new ArrayList<>();
            for (Map<String, Object> item : list(root.get("items"))) {
                result.add(String.valueOf(item.get("path")));
            }
            return result;
        }

        static long asLong(Object value) {
            if (value instanceof Number number) {
                return number.longValue();
            }
            throw new IllegalArgumentException("expected a JSON number, got " + value);
        }

        static String write(Object value) {
            StringBuilder out = new StringBuilder();
            writeValue(out, value, 0);
            out.append('\n');
            return out.toString();
        }

        private static void writeValue(StringBuilder out, Object value, int depth) {
            if (value == null) {
                out.append("null");
            } else if (value instanceof String text) {
                writeString(out, text);
            } else if (value instanceof Number || value instanceof Boolean) {
                out.append(value);
            } else if (value instanceof Map<?, ?> raw) {
                out.append('{');
                boolean first = true;
                for (Map.Entry<?, ?> entry : raw.entrySet()) {
                    if (!first) {
                        out.append(',');
                    }
                    first = false;
                    out.append('\n').append("  ".repeat(depth + 1));
                    writeString(out, String.valueOf(entry.getKey()));
                    out.append(": ");
                    writeValue(out, entry.getValue(), depth + 1);
                }
                if (!raw.isEmpty()) {
                    out.append('\n').append("  ".repeat(depth));
                }
                out.append('}');
            } else if (value instanceof List<?> raw) {
                out.append('[');
                boolean first = true;
                for (Object item : raw) {
                    if (!first) {
                        out.append(',');
                    }
                    first = false;
                    out.append('\n').append("  ".repeat(depth + 1));
                    writeValue(out, item, depth + 1);
                }
                if (!raw.isEmpty()) {
                    out.append('\n').append("  ".repeat(depth));
                }
                out.append(']');
            } else {
                writeString(out, value.toString());
            }
        }

        private static void writeString(StringBuilder out, String text) {
            out.append('"');
            for (char character : text.toCharArray()) {
                switch (character) {
                    case '"': out.append("\\\""); break;
                    case '\\': out.append("\\\\"); break;
                    case '\n': out.append("\\n"); break;
                    case '\r': out.append("\\r"); break;
                    case '\t': out.append("\\t"); break;
                    default:
                        if (character < 0x20) {
                            out.append(String.format("\\u%04x", (int) character));
                        } else {
                            out.append(character);
                        }
                }
            }
            out.append('"');
        }

        private Object value() {
            whitespace();
            if (index >= source.length()) {
                throw new IllegalArgumentException("unexpected end of JSON");
            }
            char next = source.charAt(index);
            switch (next) {
                case '{': return object();
                case '[': return array();
                case '"': return string();
                case 't': literal("true"); return Boolean.TRUE;
                case 'f': literal("false"); return Boolean.FALSE;
                case 'n': literal("null"); return null;
                default: return number();
            }
        }

        private Map<String, Object> object() {
            Map<String, Object> result = new LinkedHashMap<>();
            index++;
            whitespace();
            if (peek('}')) {
                index++;
                return result;
            }
            while (true) {
                whitespace();
                String key = string();
                whitespace();
                expect(':');
                result.put(key, value());
                whitespace();
                if (peek('}')) {
                    index++;
                    return result;
                }
                expect(',');
            }
        }

        private List<Object> array() {
            List<Object> result = new ArrayList<>();
            index++;
            whitespace();
            if (peek(']')) {
                index++;
                return result;
            }
            while (true) {
                result.add(value());
                whitespace();
                if (peek(']')) {
                    index++;
                    return result;
                }
                expect(',');
            }
        }

        private String string() {
            expect('"');
            StringBuilder result = new StringBuilder();
            while (true) {
                char next = source.charAt(index++);
                if (next == '"') {
                    return result.toString();
                }
                if (next != '\\') {
                    result.append(next);
                    continue;
                }
                char escaped = source.charAt(index++);
                switch (escaped) {
                    case '"': result.append('"'); break;
                    case '\\': result.append('\\'); break;
                    case '/': result.append('/'); break;
                    case 'b': result.append('\b'); break;
                    case 'f': result.append('\f'); break;
                    case 'n': result.append('\n'); break;
                    case 'r': result.append('\r'); break;
                    case 't': result.append('\t'); break;
                    case 'u':
                        result.append((char) Integer.parseInt(
                            source.substring(index, index + 4), 16));
                        index += 4;
                        break;
                    default:
                        throw new IllegalArgumentException("bad JSON escape \\" + escaped);
                }
            }
        }

        private Object number() {
            int start = index;
            while (index < source.length() && "+-0123456789.eE".indexOf(source.charAt(index)) >= 0) {
                index++;
            }
            String text = source.substring(start, index);
            if (text.isEmpty()) {
                throw new IllegalArgumentException("unexpected JSON at offset " + start);
            }
            if (text.contains(".") || text.contains("e") || text.contains("E")) {
                return Double.parseDouble(text);
            }
            return Long.parseLong(text);
        }

        private void literal(String text) {
            if (!source.startsWith(text, index)) {
                throw new IllegalArgumentException("expected " + text + " at offset " + index);
            }
            index += text.length();
        }

        private void expect(char character) {
            whitespace();
            if (index >= source.length() || source.charAt(index) != character) {
                throw new IllegalArgumentException("expected '" + character + "' at offset " + index);
            }
            index++;
        }

        private boolean peek(char character) {
            return index < source.length() && source.charAt(index) == character;
        }

        private void whitespace() {
            while (index < source.length() && Character.isWhitespace(source.charAt(index))) {
                index++;
            }
        }
    }

    // -- small value types ---------------------------------------------------

    private static final class Result {
        final String detail;
        final String code;

        Result(String detail, String code) {
            this.detail = detail;
            this.code = code;
        }
    }

    private static final class CaseFailure extends RuntimeException {
        final String code = "";

        CaseFailure(String message) {
            super(message);
        }
    }

    private static final class KdFailure extends RuntimeException {
        final String name;

        KdFailure(int code, String message) {
            super(message);
            this.name = KylinDriver.errorName(code);
        }
    }

    private static final class SetupFailure extends RuntimeException {
        SetupFailure(String message) {
            super(message);
        }
    }
}
