import { expect } from 'vitest'
import { parse as babelParse } from '@babel/parser'
import { Compiler, FervidCompileOptions, FervidJsCompilerOptions, type FervidTransformAssetUrlsOptions } from '..'
import type { SFCParseOptions, SFCScriptCompileOptions, SFCTemplateCompileOptions } from '@vue/compiler-sfc'

// Keep Vue's script options intact, skip tests depending on unsupported options
export type ScriptOptions = Partial<FervidCompileOptions & SFCScriptCompileOptions>

export const mockId = 'xxxxxxxx'

// https://github.com/vuejs/core/blob/272ab9fbdcb1af0535108b9f888e80d612f9171d/packages/compiler-sfc/__tests__/utils.ts#L11-L24
export function compile(
  src: string,
  options?: ScriptOptions,
  compilerOptions?: FervidJsCompilerOptions & Pick<SFCParseOptions, 'filename'>,
  logErrors = false,
) {
  const { filename, ...nativeOptions } = compilerOptions ?? {}
  const normalizedOptions: FervidCompileOptions = {
    filename: filename ?? options?.filename ?? 'anonymous.vue',
    id: options?.id ?? mockId,
    isCustomElement:
      options?.isCustomElement ?? (typeof options?.customElement === 'boolean' ? options.customElement : undefined),
    genDefaultAs: options?.genDefaultAs,
    inlineTemplate: options?.inlineTemplate,
    outputSetupBindings: options?.outputSetupBindings,
  }

  const compiler = new Compiler({
    ...nativeOptions,
    isProduction: options?.isProd ?? nativeOptions.isProduction,
    sourceMap: options?.sourceMap ?? nativeOptions.sourceMap,
    propsDestructure: options?.propsDestructure ?? nativeOptions.propsDestructure,
    ssr: options?.templateOptions?.ssr ?? nativeOptions.ssr,
    script: {
      ...nativeOptions.script,
      hoistStatic: options?.hoistStatic ?? nativeOptions.script?.hoistStatic,
      sourceMap: options?.sourceMap ?? nativeOptions.script?.sourceMap,
    },
    template: {
      ...nativeOptions.template,
      transformAssetUrls:
        nativeAssetOptions(options?.templateOptions?.transformAssetUrls) ?? nativeOptions.template?.transformAssetUrls,
    },
  })
  const result = compiler.compileSync(src, normalizedOptions)

  if (result.errors.length && logErrors) {
    console.warn(result.errors[0])
  }

  return {
    content: result.code,
    errors: result.errors,
    bindings: result.setupBindings,
    map: result.sourceMap,
  }
}

export function assertCode(code: string) {
  // parse the generated code to make sure it is valid
  try {
    babelParse(code, {
      sourceType: 'module',
      plugins: ['typescript'],
    })
  } catch (e: any) {
    console.log(code)
    throw e
  }
  expect(code).toMatchSnapshot()
}

// Upstream source-map position helper; this does not compare generated JS tokens
export function getPositionInCode(code: string, token: string) {
  const generatedOffset = code.indexOf(token)
  let line = 1
  let lastNewLinePos = -1
  for (let i = 0; i < generatedOffset; i++) {
    if (code.charCodeAt(i) === 10 /* newline char code */) {
      line++
      lastNewLinePos = i
    }
  }
  return { line, column: lastNewLinePos === -1 ? generatedOffset : generatedOffset - lastNewLinePos - 1 }
}

// Project only native asset controls; legacy tag maps have no native equivalent
export function nativeAssetOptions(
  options: SFCTemplateCompileOptions['transformAssetUrls'],
): boolean | FervidTransformAssetUrlsOptions | undefined {
  if (typeof options !== 'object' || options === null) return options
  const native: FervidTransformAssetUrlsOptions = {}
  if (typeof options.base === 'string') native.base = options.base
  if (typeof options.includeAbsolute === 'boolean') native.includeAbsolute = options.includeAbsolute
  if (options.tags && !Array.isArray(options.tags)) native.tags = options.tags
  return native
}
