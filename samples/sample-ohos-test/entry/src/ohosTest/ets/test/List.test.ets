/*
 * The on-device self-test entry point (`hvigorw ohosTest` / DevEco's
 * "Run Test"). It reuses the exact runner the UI button uses, so a green suite
 * is the same 11 + 20 cases, not a parallel implementation.
 */

import e2eTest from './E2E.test';

export default function testsuite(): void {
  e2eTest();
}
