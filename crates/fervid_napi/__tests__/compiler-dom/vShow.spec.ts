import { describe, expect, test } from 'vitest'
import { compileTemplate } from '../template-utils'

// https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-dom/__tests__/transforms/vShow.spec.ts
describe('compiler: v-show transform', () => {
  test('simple expression', () => {
    const { code, errors } = compileTemplate(`<div v-show="a"/>`)
    expect(errors).toHaveLength(0)
    expect(code).toContain('_withDirectives(')
    expect(code).toContain('_vShow,')
    expect(code).toContain('_ctx.a')
    expect(code).toMatchSnapshot()
  })
  test('should raise error if has no expression', () => {
    const { code, errors } = compileTemplate(`<div v-show/>`)
    expect(errors).toMatchObject([{ message: expect.stringContaining('DirectiveMissingValue') }])
    expect(code).toBe('')
  })
})
