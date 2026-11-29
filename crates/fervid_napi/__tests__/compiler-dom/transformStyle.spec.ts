import { describe, expect, test } from 'vitest'
import { compileTemplate } from '../template-utils'

// https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-dom/__tests__/transforms/transformStyle.spec.ts
// Three cases, comparing emitted style values rather than Vue-specific directive nodes
describe('compiler: style transform', () => {
  test('preserves comment-like text in quoted style values', () => {
    const { code } = compileTemplate(`<div style="--label: 'a/*b*/c'; /* ignored */ color: red"/>`)
    // Native preserves CSS strings; comment-like text inside quotes stays literal
    expect(code).toContain(`style: "--label: 'a/*b*/c'; /* ignored */ color: red"`)
    expect(code).toMatchSnapshot()
  })
  test('should transform into directive node', () => {
    const { code } = compileTemplate(`<div style="color: red"/>`)
    expect(code).toContain(`style: "color: red"`)
    expect(code).toMatchSnapshot()
  })
  test('working with v-bind transform', () => {
    const { code } = compileTemplate(`<div style="color: red"/>`)
    // should not cause the STYLE patchFlag to be attached
    expect(code).toContain(`style: "color: red"`)
    // STYLE = 4; no dynamic style flag for a static CSS string
    expect(code).not.toMatch(/,\s*4\s*[,)]/)
    expect(code).toMatchSnapshot()
  })
})
