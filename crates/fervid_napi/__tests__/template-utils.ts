import { Compiler, type FervidJsCompilerOptions } from '..'
import { assertCode } from './utils'
import { execFileSync } from 'node:child_process'
import { createRequire } from 'node:module'
import type { CompilerOptions } from '@vue/compiler-sfc'

// vSlot's upstream helper additionally selects transformText explicitly
export type TemplateOptions = CompilerOptions & { transformText?: boolean }

// NAPI does not expose AST/IR
export function compileTemplate(source: string, options?: TemplateOptions, nativeOptions?: FervidJsCompilerOptions) {
  return new Compiler({
    ...nativeOptions,
    template: { transformAssetUrls: false, ...nativeOptions?.template },
  }).compileSync(`<template>${source}</template>`, {
    filename: options?.filename ?? 'anonymous.vue',
    id: '',
  })
}

// Invalid mixed slots currently panic, handle it gracefully for now.
// TODO: Remove and fix the panics
export function compileTemplateIsolated(
  source: string,
  _options?: CompilerOptions,
): ReturnType<typeof compileTemplate> {
  const entry = createRequire(import.meta.url).resolve('..')
  const script = `const { Compiler } = require(process.argv[1]);
    const result = new Compiler({ template: { transformAssetUrls: false } }).compileSync(
      '<template>' + process.argv[2] + '</template>', { filename: 'anonymous.vue', id: '' });
    process.stdout.write(JSON.stringify(result));`
  try {
    return JSON.parse(
      execFileSync(process.execPath, ['-e', script, entry, source], {
        encoding: 'utf8',
        timeout: 15000,
        stdio: ['ignore', 'pipe', 'pipe'],
      }),
    )
  } catch (error) {
    const failure = error as Error & { stderr?: string; signal?: string; status?: number }
    throw new Error(
      `Native template compilation failed (${failure.signal ?? failure.status}):\n${failure.stderr ?? failure.message}`,
    )
  }
}

// Native-only snapshots preserve full output; private transform state needs Rust tests
export function checkTemplate(source: string, options?: TemplateOptions) {
  const native = compileTemplate(source, options)
  assertCode(native.code)
  return native
}
