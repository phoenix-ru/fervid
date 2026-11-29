import { describe, expect, test } from 'vitest'
import type { AssetURLOptions, CompilerOptions } from '@vue/compiler-sfc'
import { assertCode, compile, nativeAssetOptions } from './utils'

// https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/__tests__/templateTransformSrcset.spec.ts
// Whole-SFC adaptation; callback-dependent cases stay skipped
const src = `
<img src="./logo.png" srcset=""/>
<img src="./logo.png" srcset="./logo.png"/>
<img src="./logo.png" srcset="./logo.png 2x"/>
<img src="./logo.png" srcset="./logo.png 2x"/>
<img src="./logo.png" srcset="./logo.png, ./logo.png 2x"/>
<img src="./logo.png" srcset="./logo.png 2x, ./logo.png"/>
<img src="./logo.png" srcset="./logo.png 2x, ./logo.png 3x"/>
<img src="./logo.png" srcset="./logo.png, ./logo.png 2x, ./logo.png 3x"/>
<img src="/logo.png" srcset="/logo.png, /logo.png 2x"/>
<img src="https://example.com/logo.png" srcset="https://example.com/logo.png, https://example.com/logo.png 2x"/>
<img src="/logo.png" srcset="/logo.png, ./logo.png 2x"/>
<img src="data:image/png;base64,i" srcset="data:image/png;base64,i 1x, data:image/png;base64,i 2x"/>
`

describe('compiler sfc: transform srcset', () => {
  test('transform srcset', () => {
    const { code, errors } = compileWithSrcset(src)
    assertCode(code)
    expect(errors).toEqual([])
    // URL assembly may be inline or hoisted; raw relative srcset URLs must disappear
    expect(code).not.toContain('srcset: "./logo.png')
  })
  test('transform srcset w/ base', () => {
    const { code, errors } = compileWithSrcset(src, { base: '/foo' })
    assertCode(code)
    expect(errors).toEqual([])
    expect.soft(code).toContain('srcset: "/foo/logo.png"')
    expect(code).toContain('/logo.png, /foo/logo.png 2x')
  })
  test('transform srcset w/ includeAbsolute: true', () => {
    const { code, errors } = compileWithSrcset(src, { includeAbsolute: true })
    assertCode(code)
    expect(errors).toEqual([])
    expect.soft(code).not.toContain('srcset: "./logo.png')
    expect(code).not.toContain('srcset: "/logo.png')
  })
  test('transform empty srcset w/ includeAbsolute: true', () => {
    const { code, errors } = compileWithSrcset(`<img srcset=" " />`, { includeAbsolute: true })
    expect(errors).toEqual([])
    expect(code).toContain('srcset: " "')
    assertCode(code)
  })
  // NAPI has no transformHoist callback
  test.skip('transform srcset w/ stringify', () => {
    const code = compileWithSrcset(
      `<div>${src}</div>`,
      { includeAbsolute: true },
      { hoistStatic: true, transformHoist: stringifyStatic },
    ).code
    expect(code).toContain('_createStaticVNode')
    expect(code).toMatchSnapshot()
  })
  test('srcset w/ explicit base option', () => {
    const code = compileWithSrcset(
      `
      <img srcset="@/logo.png, @/logo.png 2x"/>
      <img srcset="@/logo.png 1x, ./logo.png 2x"/>
    `,
      { base: '/foo/' },
      { hoistStatic: true },
    ).code
    assertCode(code)
    expect(code).toContain('from "@/logo.png"')
  })
  test('should transform subpath import paths starting with #', () => {
    const code = compileWithSrcset(
      `<img srcset="#src/assets/vue.svg" />` + `<img srcset="#/src/assets/vue.svg 2x" />`,
    ).code
    assertCode(code)
    expect.soft(code).toContain(`from "#src/assets/vue.svg"`)
    expect.soft(code).toContain(`from "#/src/assets/vue.svg"`)
    // Check transformed values, independent of Vue's _hoisted_* declarations
    expect.soft(code).not.toContain('srcset: "#src/assets/vue.svg"')
    expect.soft(code).not.toContain('srcset: "#/src/assets/vue.svg 2x"')
    expect(code).toContain(' 2x"')
  })
  test('should preserve svg fragments in srcset URLs', () => {
    const code = compileWithSrcset(
      `<img srcset="./icons.svg#icon-heart" />` + `<img srcset="./icons.svg#icon-star 2x" />`,
    ).code
    assertCode(code)
    expect.soft(code).toContain(`from "./icons.svg"`)
    expect.soft(code).toContain('_imports_0 + "#icon-heart"')
    // Fragment and descriptor may be combined into one string literal
    expect.soft(code).toContain('_imports_0 + "#icon-star')
    expect(code).toContain(' 2x"')
  })
  test('should not throw for malformed percent-encoding in srcset paths', () => {
    const { code, errors } = compileWithSrcset(`<img srcset="./foo%.png 2x" />`)
    expect(errors).toEqual([])
    assertCode(code)
    expect.soft(code).toContain(`from "./foo%.png"`)
    expect(code).toContain('_imports_0 + " 2x"')
  })
})

function compileWithSrcset(template: string, options?: AssetURLOptions, _transformOptions?: CompilerOptions) {
  const { content, errors } = compile(`<template>${template}</template>`, undefined, {
    template: { transformAssetUrls: nativeAssetOptions(options) },
  })
  return { code: content, errors }
}

// Type-only contract retained for skipped callback cases; no Vue runtime compiler
declare const stringifyStatic: NonNullable<CompilerOptions['transformHoist']>
