/*
 * KylinDriver core-only example: call the C ABI directly, no wrapper.
 *
 * Usage:
 *   kylindriver_core_only <data_dir> <webdav_endpoint> <username> <password>
 *
 * The endpoint must be a WebDAV collection URL (for example
 * https://nas.example/dav/). The example writes one item, reads it back,
 * lists the provider, then deletes it.
 */

#include "kylindriver.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static int fail(const char *operation, kd_result code) {
    fprintf(stderr, "%s failed: %s (%d)\n", operation, kd_error_message(code), (int)code);
    return 1;
}

static void print_providers(kd_client *client) {
    uint32_t count = 0;
    kd_result code = kd_provider_count(client, &count);
    if (code != KD_OK) {
        fail("kd_provider_count", code);
        return;
    }
    printf("Providers (%u):\n", count);
    for (uint32_t i = 0; i < count; i++) {
        kd_provider_info info;
        memset(&info, 0, sizeof(info));
        code = kd_provider_info_get(client, i, &info);
        if (code != KD_OK) {
            fail("kd_provider_info_get", code);
            return;
        }
        printf("  %-20s %-24s %s\n", info.kind, info.label,
               info.available ? "available" : "not on this device");
    }
}

int main(int argc, char **argv) {
    if (argc != 5) {
        fprintf(stderr,
                "usage: %s <data_dir> <webdav_endpoint> <username> <password>\n",
                argv[0]);
        return 2;
    }

    printf("KylinDriver ABI version: 0x%08x\n", kd_version());

    kd_client_config config;
    memset(&config, 0, sizeof(config));
    config.data_dir = argv[1];
    config.interval_ms = 60000;
    config.on_reconnect = true;
    config.metered_ok = true;
    config.log_level = 2;

    kd_client *client = NULL;
    kd_result code = kd_client_new(&config, &client);
    if (code != KD_OK) {
        return fail("kd_client_new", code);
    }

    print_providers(client);

    kd_connect_request request;
    memset(&request, 0, sizeof(request));
    request.kind = "webdav";
    request.label = "Example NAS";
    request.endpoint = argv[2];
    request.username = argv[3];
    request.password = argv[4];

    kd_provider *provider = NULL;
    code = kd_provider_connect(client, &request, &provider);
    if (code != KD_OK) {
        kd_client_free(client);
        return fail("kd_provider_connect", code);
    }

    const char *path = "hello.txt";
    const char *payload = "hello from the C ABI";
    code = kd_put(client, provider, path, (const uint8_t *)payload,
                  (uint64_t)strlen(payload));
    if (code != KD_OK) {
        fail("kd_put", code);
        goto cleanup;
    }
    printf("put %s (%zu bytes, local-first)\n", path, strlen(payload));

    uint64_t needed = 0;
    code = kd_get(client, provider, path, NULL, 0, &needed);
    if (code != KD_E_BUFFER_TOO_SMALL) {
        fail("kd_get (size query)", code);
        goto cleanup;
    }

    uint8_t *buffer = (uint8_t *)malloc(needed ? needed : 1);
    if (buffer == NULL) {
        fprintf(stderr, "out of memory\n");
        goto cleanup;
    }
    code = kd_get(client, provider, path, buffer, needed, &needed);
    if (code != KD_OK) {
        free(buffer);
        fail("kd_get", code);
        goto cleanup;
    }
    printf("get %s -> %.*s\n", path, (int)needed, (const char *)buffer);
    free(buffer);

    kd_list_page page;
    memset(&page, 0, sizeof(page));
    uint32_t list_len = 0;
    code = kd_list(client, provider, "", &page, NULL, 0, &list_len);
    if (code != KD_E_BUFFER_TOO_SMALL) {
        fail("kd_list (size query)", code);
        goto cleanup;
    }
    char *json = (char *)malloc(list_len ? list_len : 1);
    if (json == NULL) {
        fprintf(stderr, "out of memory\n");
        goto cleanup;
    }
    code = kd_list(client, provider, "", &page, json, list_len, &list_len);
    if (code != KD_OK) {
        free(json);
        fail("kd_list", code);
        goto cleanup;
    }
    printf("list -> %.*s\n", (int)list_len, json);
    free(json);

    code = kd_delete(client, provider, path);
    if (code != KD_OK) {
        fail("kd_delete", code);
        goto cleanup;
    }
    printf("delete %s (queued)\n", path);

cleanup:
    /* Releasing the handle keeps the provider row and its credentials for the
       next run; kd_provider_disconnect is the explicit destructive call. */
    kd_provider_free(provider);
    kd_client_free(client);
    return code == KD_OK ? 0 : 1;
}
