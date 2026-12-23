import { defineConfig } from 'vitest/config'

export default defineConfig({
  test: {
    include: ['**/*.spec.ts'],
    coverage: {
      reporter: ['json'],
    },
    environment: 'node',
    env: process.env.FERVID_TEST_FORCE_WASI === 'error' ? { NAPI_RS_FORCE_WASI: 'error' } : {},
    deps: {
      interopDefault: false,
    },
  },
})
