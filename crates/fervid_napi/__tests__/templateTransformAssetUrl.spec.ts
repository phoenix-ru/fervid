import { describe, expect, test } from 'vitest'
import type { AssetURLOptions, CompilerOptions } from '@vue/compiler-sfc'
import { assertCode, compile, nativeAssetOptions } from './utils'

describe('compiler sfc: transform asset url', () => {
  test('transform assetUrls', () => {
    const result = compileWithAssetUrls(`
			<img src="./logo.png"/>
			<img src="~fixtures/logo.png"/>
			<img src="~/fixtures/logo.png"/>
			<img src="http://example.com/fixtures/logo.png"/>
			<img src="//example.com/fixtures/logo.png"/>
			<img src="/fixtures/logo.png"/>
			<img src="data:image/png;base64,i"/>
		`)

    assertCode(result.code)
  })

  /**
   * vuejs/component-compiler-utils#22 Support uri fragment in transformed require
   */
  test('support uri fragment', () => {
    const result = compileWithAssetUrls(
      '<use href="~@svg/file.svg#fragment"></use>' + '<use href="~@svg/file.svg#fragment"></use>',
      {},
      { hoistStatic: true },
    )
    assertCode(result.code)
    expect(result.code).toContain('from "@svg/file.svg"')
    expect(result.code).toContain('href: _imports_0 + "#fragment"')
  })

  /**
   * vuejs/component-compiler-utils#22 Support uri fragment in transformed require
   */
  test('support uri is empty', () => {
    const result = compileWithAssetUrls('<use href="~"></use>')

    assertCode(result.code)
  })

  test('with explicit base', () => {
    // Correction: vuejs-core uses the following input which is not valid HTML
    // due to <img> tag being a void tag and </img> not being allowed,
    // so Fervid parses but refuses to transform it.
    // `<img src="./bar.png"></img>` + // -> /foo/bar.png
    //   `<img src="bar.png"></img>` + // -> bar.png (untouched)
    //   `<img src="~bar.png"></img>` + // -> still converts to import
    //   `<img src="@theme/bar.png"></img>`, // -> still converts to import

    // We therefore use the corrected test
    const { code } = compileWithAssetUrls(
      `<img src="./bar.png">` + // -> /foo/bar.png
        `<img src="bar.png">` + // -> bar.png (untouched)
        `<img src="~bar.png">` + // -> still converts to import
        `<img src="@theme/bar.png">`, // -> still converts to import
      {
        base: '/foo',
      },
    )
    expect(code).toMatch(`import _imports_0 from "bar.png"`)
    expect(code).toMatch(`import _imports_1 from "@theme/bar.png"`)
    assertCode(code)
  })

  test('with includeAbsolute: true', () => {
    const { code } = compileWithAssetUrls(
      `<img src="./bar.png"/>` +
        `<img src="/bar.png"/>` +
        `<img src="https://foo.bar/baz.png"/>` +
        `<img src="//foo.bar/baz.png"/>`,
      {
        includeAbsolute: true,
      },
    )
    assertCode(code)
  })

  // https://github.com/vitejs/vite/issues/298
  test('should not transform hash fragments', () => {
    const { code } = compileWithAssetUrls(
      `<svg viewBox="0 0 10 10" xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink">
        <defs>
          <circle id="myCircle" cx="0" cy="0" r="5" />
        </defs>
        <use x="5" y="5" xlink:href="#myCircle" />
      </svg>`,
    )
    // should not remove it
    expect(code).toMatch(`"xlink:href": "#myCircle"`)
  })

  test('should allow for full base URLs, with paths', () => {
    const { code } = compileWithAssetUrls(`<img src="./logo.png" />`, {
      base: 'http://localhost:3000/src/',
    })

    assertCode(code)
  })

  test('should allow for full base URLs, without paths', () => {
    const { code } = compileWithAssetUrls(`<img src="./logo.png" />`, {
      base: 'http://localhost:3000',
    })

    assertCode(code)
  })

  test('should allow for full base URLs, without port', () => {
    const { code } = compileWithAssetUrls(`<img src="./logo.png" />`, {
      base: 'http://localhost',
    })

    assertCode(code)
  })

  test('should allow for full base URLs, without protocol', () => {
    const { code } = compileWithAssetUrls(`<img src="./logo.png" />`, {
      base: '//localhost',
    })

    // Note: `//localhost` is not a valid URL base -> it gets transformed to `http://localhost`
    // in contrast to the official compiler
    assertCode(code)
  })

  // NAPI has no transformHoist callback
  test.skip('transform with stringify', () => {
    const { code } = compileWithAssetUrls(
      `<div>` +
        `<img src="./bar.png"/>` +
        `<img src="/bar.png"/>` +
        `<img src="https://foo.bar/baz.png"/>` +
        `<img src="//foo.bar/baz.png"/>` +
        `<img src="./bar.png"/>` +
        `</div>`,
      { includeAbsolute: true },
      { hoistStatic: true, transformHoist: stringifyStatic },
    )
    expect(code).toContain('_createStaticVNode')
    expect(code).toMatchSnapshot()
  })

  // NAPI has no transformHoist callback
  test.skip('transform with stringify with space in absolute filename', () => {
    const { code } = compileWithAssetUrls(
      `<div><img src="/foo bar.png"/></div>`,
      { includeAbsolute: true },
      { hoistStatic: true, transformHoist: stringifyStatic },
    )
    expect(code).toContain('_createElementVNode')
    expect(code).toContain(`import _imports_0 from "/foo bar.png"`)
  })

  // NAPI has no transformHoist callback
  test.skip('transform with stringify with space in relative filename', () => {
    const { code } = compileWithAssetUrls(
      `<div><img src="./foo bar.png"/></div>`,
      { includeAbsolute: true },
      { hoistStatic: true, transformHoist: stringifyStatic },
    )
    expect(code).toContain('_createElementVNode')
    expect(code).toContain(`import _imports_0 from "./foo bar.png"`)
  })

  // https://github.com/vuejs/core/issues/9919
  test('should transform subpath import paths', () => {
    const { code } = compileWithAssetUrls(`<img src="#src/assets/vue.svg" />` + `<img src="#/src/assets/vue.svg" />`)
    assertCode(code)
    expect.soft(code).toContain(`from "#src/assets/vue.svg"`)
    expect(code).toContain(`from "#/src/assets/vue.svg"`)
  })

  test('should not transform pure hash values for custom asset URL tags', () => {
    const { code } = compileWithAssetUrls(
      `<foo bar="#fragment" />` + `<foo bar="#src/assets/vue.svg" />` + `<foo bar="#/src/assets/vue.svg" />`,
      { tags: { foo: ['bar'] } },
    )
    expect(code).toContain(`bar: "#fragment"`)
    expect(code).toContain(`bar: "#src/assets/vue.svg"`)
    expect(code).toContain(`bar: "#/src/assets/vue.svg"`)
    expect(code).not.toContain(`from "#fragment"`)
    expect(code).not.toContain(`from "#src/assets/vue.svg"`)
    expect(code).not.toContain(`from "#/src/assets/vue.svg"`)
  })

  test('should not throw for malformed percent-encoding in asset paths', () => {
    const { code, errors } = compileWithAssetUrls(`<img src="./foo%.png" />`)
    expect(errors).toEqual([])
    expect(code).toContain(`from "./foo%.png"`)
  })

  test('should not transform hash fragments on <image>', () => {
    // `<image href="#...">` is an in-document fragment reference to another
    // SVG element (like `<use>`), not a Node.js subpath import specifier.
    const { code } = compileWithAssetUrls(`<svg><image href="#" /><image href="#myClip" /></svg>`, {
      includeAbsolute: true,
    })
    expect(code).toContain(`href: "#"`)
    expect(code).toContain(`href: "#myClip"`)
    expect(code).not.toContain(`from "#"`)
    expect(code).not.toContain(`from "#myClip"`)
  })

  test('should not transform bare `#` value into an import', () => {
    // A bare `#` is never a valid module specifier and should always be left
    // untouched, even on tags that otherwise support subpath imports.
    const { code } = compileWithAssetUrls(`<img src="#" />`, { includeAbsolute: true })
    expect(code).toContain(`src: "#"`)
    expect(code).not.toContain(`from "#"`)
  })
})

// NAPI exposes whole-SFC compilation, not individual asset transforms
function compileWithAssetUrls(template: string, options?: AssetURLOptions, _transformOptions?: CompilerOptions) {
  const { content, errors } = compile(`<template>${template}</template>`, undefined, {
    template: { transformAssetUrls: nativeAssetOptions(options) },
  })
  return { code: content, errors }
}

// Type-only contract retained for skipped callback cases; no Vue runtime compiler
declare const stringifyStatic: NonNullable<CompilerOptions['transformHoist']>
