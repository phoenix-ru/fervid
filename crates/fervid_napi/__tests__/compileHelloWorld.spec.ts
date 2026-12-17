import { test, expect } from 'vitest'

import { Compiler, FervidCompileOptions } from '../index'

const options: FervidCompileOptions = {
  filename: 'anonymous.vue',
  id: ''
}

const HELLO_WORLD = `
<template>
  <div class="simple compiler input">
    Hello, {{ compilerName }}!
  </div>
</template>

<script setup>
import { ref } from 'vue'

const compilerName = ref('fervid')
</script>
`

test('should work', () => {
  expect(new Compiler().compileSync(HELLO_WORLD, options).code).toMatchInlineSnapshot(`
    "import { ref } from 'vue';
    import { createElementBlock as _createElementBlock, openBlock as _openBlock, toDisplayString as _toDisplayString } from "vue";
    export default {
        __name: "anonymous",
        render (_ctx, _cache, $props, $setup, $data, $options) {
            return (_openBlock(), _createElementBlock("div", {
                class: "simple compiler input"
            }, " Hello, " + _toDisplayString($setup.compilerName) + "! ", 1));
        },
        setup (__props, { expose: __expose }) {
            __expose();
            const compilerName = ref('fervid');
            return {
                compilerName
            };
        }
    };
    "
  `)

  expect(new Compiler({ isProduction: true }).compileSync(HELLO_WORLD, options).code).toMatchInlineSnapshot(`
    "import { ref } from 'vue';
    import { createElementBlock as _createElementBlock, openBlock as _openBlock, toDisplayString as _toDisplayString } from "vue";
    export default {
        __name: "anonymous",
        setup () {
            const compilerName = ref('fervid');
            return (_ctx, _cache)=>(_openBlock(), _createElementBlock("div", {
                    class: "simple compiler input"
                }, " Hello, " + _toDisplayString(compilerName.value) + "! ", 1));
        }
    };
    "
  `)
})

test('explicitly disables template inlining in production', () => {
  const compiler = new Compiler({ isProduction: true })
  const result = compiler.compileSync(HELLO_WORLD, { ...options, inlineTemplate: false })
  expect(result.errors).toEqual([])
  expect(result.code).toContain('render (')
})

test('shares parser and asset options with async calls across settings replacements', async () => {
  const compiler = new Compiler({
    parserOptions: { ignoreEmpty: false, interpolationDelimiters: ['[[', ']]'] },
    template: { transformAssetUrls: { tags: { img: ['data-src'] } } },
  })
  const source = '<template><div>[[ label ]]<img data-src="./avatar.png"/></div></template><style></style>'
  const pending = compiler.compileAsync(source, options)

  compiler.options = { template: { transformAssetUrls: false } }
  const after = compiler.compileSync(source, options)
  expect(after.code).toContain('[[ label ]]')
  expect(after.code).not.toContain('from "./avatar.png"')
  expect(after.styles).toEqual([])

  await expect(pending).resolves.toMatchObject({
    errors: [],
    code: expect.stringMatching(/from "\.\/avatar\.png"[\s\S]*_toDisplayString\(_ctx\.label\)/),
    styles: [expect.objectContaining({ code: '', lang: 'css' })],
  })
})

test('uses compiler props destructure and diagnostic output options', () => {
  const compiler = new Compiler({
    propsDestructure: 'error',
    outputOptions: { errorLinesColumns: true },
  })
  const source = '<script setup>\nconst { value } = defineProps(["value"])\n</script>'
  expect(compiler.compileSync(source, options).errors).toEqual([
    expect.objectContaining({
      message: expect.stringContaining('DefinePropsDestructureForbidden'),
      startLineNumber: 2,
    }),
  ])
})

test('uses the supplied scope ID, or hashes the source when it is omitted', () => {
  const compiler = new Compiler()
  const source = '<template><p/></template><style scoped>p { color: red }</style>'
  const explicit = compiler.compileSync(source, { filename: options.filename, id: 'data-v-custom' })
  expect(explicit.code).toContain('__scopeId: "data-v-custom"')
  expect(explicit.styles[0].code).toContain('[data-v-custom]')

  const fallback = compiler.compileSync(source, { filename: options.filename })
  expect(fallback.code).toMatch(/__scopeId: "data-v-[0-9a-f]+"/)
})
