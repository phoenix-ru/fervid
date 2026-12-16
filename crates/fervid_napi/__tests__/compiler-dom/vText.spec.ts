import { describe, expect, it } from 'vitest'
import { compileTemplate } from '../template-utils'

// https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-dom/__tests__/transforms/vText.spec.ts
// Three source-to-render cases; private AST shape assertions remain Rust-side
describe('compiler: v-text transform', () => {
  it('should convert v-text to textContent', () => {
    const { code, errors } = compileTemplate(`<div v-text="test"/>`)
    expect(errors).toHaveLength(0)
    expect(code).toContain(`textContent: _toDisplayString(_ctx.test)`)
    expect(code).toContain('null, 8, [')
    expect(code).toMatchSnapshot()
  })
  it('should raise error and ignore children when v-text is present', () => {
    const { code, errors } = compileTemplate(`<div v-text="test">hello</div>`)
    expect(errors).toEqual(
      expect.arrayContaining([expect.objectContaining({ message: expect.stringContaining('VTextWithChildren') })]),
    )
    expect(code).toContain(`textContent: _toDisplayString(_ctx.test)`)
    expect(code).toContain('null, 8, [')
    expect(code).not.toContain('hello') // <-- children should have been removed
    expect(code).toMatchSnapshot()
  })
  it('should raise error if has no expression', () => {
    const { code, errors } = compileTemplate(`<div v-text></div>`)
    expect(errors).toMatchObject([{ message: expect.stringContaining('DirectiveMissingValue') }])
    expect(code).toBe('')
  })
})
