// Run with the Electron app's vitest (apps/desktop/node_modules), from the repo root:
//   apps/desktop/node_modules/.bin/vitest run --config apps/desktop-rune/tests-js/vitest.config.mjs
// No `vitest/config` import: this directory has no node_modules of its own.
export default {
  test: {
    root: import.meta.dirname,
    include: ['*.test.ts'],
    environment: 'node',
    testTimeout: 60_000
  }
}
