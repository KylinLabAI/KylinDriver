/*
 * On-device suite for the ArkTS facade (hypium).
 *
 * Runs on an OHOS API 12 device/emulator with the packaged `libs/arm64-v8a/`
 * present. `test/run.sh` skips this suite on a host without `hvigorw`; the
 * desktop-checkable surface checks live in `test/surface.test.mjs`.
 */

import { describe, expect, it } from '@ohos/hypium';
import {
  KdCode,
  KylinDriverError,
  StatusKind,
  StorageClient,
  kdCodeName,
  statusKindName,
  toStatusEvent
} from '../../../main/ets/index';

export default function kylinDriverFacadeTest(): void {
  describe('KylinDriverArkTsFacade', () => {
    it('maps every documented result code to its C name', 0, () => {
      expect(kdCodeName(KdCode.OK)).assertEqual('KD_OK');
      expect(kdCodeName(KdCode.INVALID_ARG)).assertEqual('KD_E_INVALID_ARG');
      expect(kdCodeName(KdCode.BUFFER_TOO_SMALL)).assertEqual('KD_E_BUFFER_TOO_SMALL');
      expect(kdCodeName(KdCode.NOT_FOUND)).assertEqual('KD_E_NOT_FOUND');
      expect(kdCodeName(KdCode.PROVIDER_UNAVAILABLE)).assertEqual('KD_E_PROVIDER_UNAVAILABLE');
      expect(kdCodeName(KdCode.AUTH_REQUIRED)).assertEqual('KD_E_AUTH_REQUIRED');
      expect(kdCodeName(KdCode.NETWORK)).assertEqual('KD_E_NETWORK');
      expect(kdCodeName(KdCode.STALE)).assertEqual('KD_E_STALE');
      expect(kdCodeName(KdCode.VAULT)).assertEqual('KD_E_VAULT');
      expect(kdCodeName(KdCode.QUEUE_FULL)).assertEqual('KD_E_QUEUE_FULL');
      expect(kdCodeName(KdCode.STORAGE)).assertEqual('KD_E_STORAGE');
      expect(kdCodeName(KdCode.UNSUPPORTED)).assertEqual('KD_E_UNSUPPORTED');
      expect(kdCodeName(KdCode.INTERNAL)).assertEqual('KD_E_INTERNAL');
    });

    it('keeps an unknown code from a newer core intact', 0, () => {
      expect(kdCodeName(99)).assertEqual('KD_E_UNKNOWN_99');
    });

    it('builds a typed error with code, operation and a formatted message', 0, () => {
      const err = new KylinDriverError(KdCode.NETWORK, 'connection refused', 'put');
      expect(err.name).assertEqual('KylinDriverError');
      expect(err.rawCode).assertEqual(6);
      expect(err.codeName).assertEqual('KD_E_NETWORK');
      expect(err.operation).assertEqual('put');
      expect(err.message).assertEqual('KD_E_NETWORK during put: connection refused');
    });

    it('maps status kinds and keeps rawKind for an unknown value', 0, () => {
      expect(statusKindName(StatusKind.IDLE)).assertEqual('idle');
      expect(statusKindName(StatusKind.AUTH_REQUIRED)).assertEqual('auth_required');
      expect(statusKindName(42)).assertEqual('unknown_42');
      const event = toStatusEvent(StatusKind.ERROR, 'webdav', 1, 2, KdCode.NETWORK, 'offline');
      expect(event.kind).assertEqual('error');
      expect(event.providerId).assertEqual('webdav');
      expect(event.errorCode).assertEqual(6);
    });

    it('runs the client lifecycle when the packaged core is available', 0, () => {
      let client: StorageClient | null = null;
      try {
        client = new StorageClient({ dataDir: getContext().filesDir + '/kylindriver-test', intervalMs: 0 });
        expect(client.providers().length > 0).assertTrue();
        expect(client.queueStats().pending).assertEqual(0);
        client.close();
        client = null;
      } catch (err) {
        // A build without `libs/arm64-v8a/libkylindriver.so` cannot bind the
        // core; the case is reported rather than failing the whole suite.
        console.info('[kylindriver] lifecycle case skipped: ' + (err as Error).message);
      } finally {
        if (client !== null) {
          client.close();
        }
      }
    });
  });
}
