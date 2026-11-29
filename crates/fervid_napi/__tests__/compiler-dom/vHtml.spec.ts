import { describe, expect, it } from 'vitest'
import { compileTemplate } from '../template-utils'

// https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-dom/__tests__/transforms/vHtml.spec.ts
// Three source-to-render cases; private AST shape assertions remain Rust-side
describe('compiler: v-html transform', () => {
  it('should convert v-html to innerHTML', () => {
    const { code, errors } = compileTemplate(`<div v-html="test"/>`)
    expect(errors).toHaveLength(0)
    expect(code).toContain(`innerHTML: _ctx.test`)
    expect(code).toContain('null, 8, [')
    expect(code).toMatchSnapshot()
  })
  it('should raise error and ignore children when v-html is present', () => {
    const { code, errors } = compileTemplate(`<div v-html="test">hello</div>`)
    expect(errors).toEqual(
      expect.arrayContaining([expect.objectContaining({ message: expect.stringContaining('VHtmlWithChildren') })]),
    )
    expect(code).toContain(`innerHTML: _ctx.test`)
    expect(code).toContain('null, 8, [')
    expect(code).not.toContain('hello') // <-- children should have been removed
    expect(code).toMatchSnapshot()
  })
  it('should raise error if has no expression', () => {
    const { errors } = compileTemplate(`<div v-html></div>`)
    // Fervid reports missing directive expressions during parsing
    expect(errors).toEqual(
      expect.arrayContaining([expect.objectContaining({ message: expect.stringContaining('DirectiveSyntax') })]),
    )
  })
})
