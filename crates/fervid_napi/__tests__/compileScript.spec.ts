import { describe, test, expect } from 'vitest'
import { assertCode, compile } from './utils'

// https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/__tests__/compileScript.spec.ts#L922-L1073
describe('SFC compile <script setup> > async/await detection', () => {
  test('expression statement', () => {
    assertAwaitDetection(`await foo`)
  })
  test('variable', () => {
    assertAwaitDetection(`const a = 1 + (await foo)`)
  })
  test('ref', () => {
    assertAwaitDetection(`let a = ref(1 + (await foo))`)
  })
  // https://github.com/vuejs/core/issues/4448
  test('nested await', () => {
    assertAwaitDetection(`await (await foo)`)
    assertAwaitDetection(`await ((await foo))`)
    assertAwaitDetection(`await (await (await foo))`)
  })
  // should prepend semicolon
  test('nested leading await in expression statement', () => {
    const code = assertAwaitDetection(`foo()\nawait 1 + await 2`)
    // SWC terminates preceding statements; no extra leading semicolon needed
    expect(code).toMatch(`foo();\n        (`)
  })
  // https://github.com/vuejs/core/issues/4596 should NOT prepend semicolon
  test('single line conditions', () => {
    const code = assertAwaitDetection(`if (false) await foo()`)
    expect(code).not.toMatch(`if (false) ;(`)
  })
  test('nested statements', () => {
    assertAwaitDetection(`if (ok) { await foo } else { await bar }`)
  })
  // https://github.com/vuejs/core/issues/15495
  test('await in switch case', () => {
    const code = assertAwaitDetection(`switch (a) {
        case 1:
          foo()
          await bar()
      }`)
    expect(code).toMatch(/foo\(\);\s*\(/)
  })
  // https://github.com/vuejs/core/issues/15495
  test('await in switch case nested in a block', () => {
    const code = assertAwaitDetection(`if (a) {
        switch (b) {
          case 1:
            qux()
            await bar()
        }
      }`)
    expect(code).toMatch(/qux\(\);\s*\(/)
  })
  test('multiple `if` nested statements', () => {
    assertAwaitDetection(`if (ok) {
        let a = 'foo'
        await 0 + await 1
        await 2
      } else if (a) {
        await 10
        if (b) {
          await 0 + await 1
        } else {
          let a = 'foo'
          await 2
        }
        if (b) {
          await 3
          await 4
        }
      } else {
        await 5
      }`)
  })
  test('multiple `if while` nested statements', () => {
    assertAwaitDetection(`if (ok) {
        while (d) {
          await 5
        }
        while (d) {
          await 5
          await 6
          if (c) {
            let f = 10
            10 + await 7
          } else {
            await 8
            await 9
          }
        }
      }`)
  })
  test('multiple `if for` nested statements', () => {
    assertAwaitDetection(`if (ok) {
        for (let a of [1,2,3]) {
          await a
        }
        for (let a of [1,2,3]) {
          await a
          await a
        }
      }`)
  })
  test('should ignore await inside functions', () => {
    // function declaration
    assertAwaitDetection(`async function foo() { await bar }`, false)
    // function expression
    assertAwaitDetection(`const foo = async () => { await bar }`, false)
    // object method
    assertAwaitDetection(`const obj = { async method() { await bar }}`, false)
    // class method
    assertAwaitDetection(`const cls = class Foo { async method() { await bar }}`, false)
  })
  // https://github.com/vuejs/core/issues/15465
  test('await statements after a nested block should be separated', async () => {
    const { content } = compile(
      `<script setup>
        if (true) {
          if (false) {}
          await Promise.resolve(1)
          await Promise.resolve(2)
        }
        </script>`,
      { genDefaultAs: '_sfc_' },
    )
    const component = new Function('_withAsyncContext', `${content.replace(/^import .*\n/, '')};return _sfc_`)(
      (getAwaitable: () => unknown) => [getAwaitable(), () => {}],
    )
    // Fervid omits an empty setup return object
    await expect(component.setup({}, { expose() {} })).resolves.toBeUndefined()
  })
})

describe('SFC compile <script setup>', () => {
  // https://github.com/vuejs/core/blob/530d9ec5f69a39246314183d942d37986c01dc46/packages/compiler-sfc/__tests__/compileScript.spec.ts#L16-L52
  test('should expose top level declarations', () => {
    const { content } = compile(`
      <script setup>
      import { x } from './x'
      let a = 1
      const b = 2
      function c() {}
      class d {}
      </script>

      <script>
      import { xx } from './x'
      let aa = 1
      const bb = 2
      function cc() {}
      class dd {}
      </script>
      `)

    expect(content).toMatch(
      `        return {
            get xx () {
                return xx;
            },
            get aa () {
                return aa;
            },
            set aa (v){
                aa = v;
            },
            bb,
            cc,
            dd,
            get x () {
                return x;
            },
            get a () {
                return a;
            },
            set a (v){
                a = v;
            },
            b,
            c,
            d
        };`,
    )

    // expect(bindings).toStrictEqual({
    //   x: BindingTypes.SETUP_MAYBE_REF,
    //   a: BindingTypes.SETUP_LET,
    //   b: BindingTypes.SETUP_CONST,
    //   c: BindingTypes.SETUP_CONST,
    //   d: BindingTypes.SETUP_CONST,
    //   xx: BindingTypes.SETUP_MAYBE_REF,
    //   aa: BindingTypes.SETUP_LET,
    //   bb: BindingTypes.LITERAL_CONST,
    //   cc: BindingTypes.SETUP_CONST,
    //   dd: BindingTypes.SETUP_CONST,
    // })
    assertCode(content)
  })

  // Difference with the original is that in TS `x` and `xx` may be types,
  // and compiler doesn't know without looking at the usage.
  // Since neither are used, they are excluded.
  test('should expose top level declarations w/ ts', () => {
    const { content } = compile(`
      <script setup lang="ts">
      import { x } from './x'
      let a = 1
      const b = 2
      function c() {}
      class d {}
      </script>

      <script lang="ts">
      import { xx } from './x'
      let aa = 1
      const bb = 2
      function cc() {}
      class dd {}
      </script>
      `)

    expect(content).toMatch(
      `        return {
            get aa () {
                return aa;
            },
            set aa (v){
                aa = v;
            },
            bb,
            cc,
            dd,
            get a () {
                return a;
            },
            set a (v){
                a = v;
            },
            b,
            c,
            d
        };`,
    )

    assertCode(content)
  })

  describe('inlineTemplate mode', () => {
    test('referencing scope components and directives', () => {
      const { content } = compile(
        `
        <script setup>
        import ChildComp from './Child.vue'
        import SomeOtherComp from './Other.vue'
        import vMyDir from './my-dir'
        </script>
        <template>
          <div v-my-dir></div>
          <ChildComp/>
          <some-other-comp/>
        </template>
        `,
        { inlineTemplate: true },
      )
      expect(content).toMatch('[\n                        _unref(vMyDir)\n                    ]')
      expect.soft(content).toMatch('_createVNode(ChildComp)')
      // kebab-case component support
      expect.soft(content).toMatch('_createVNode(SomeOtherComp)')
      assertCode(content)
    })
  })
})

describe('SFC analyze <script> bindings', () => {
// https://github.com/vuejs/core/blob/272ab9fbdcb1af0535108b9f888e80d612f9171d/packages/compiler-sfc/__tests__/compileScript.spec.ts#L1252-L1306
  describe('auto name inference', () => {
    test('basic', () => {
      const { content } = compile(
        `<script setup>const a = 1</script>
          <template>{{ a }}</template>`,
        {
          filename: 'FooBar.vue',
        },
      )
      expect(content).toMatch(`export default {
    __name: "FooBar"`)
      assertCode(content)
    })

    test('do not overwrite manual name (object)', () => {
      const { content } = compile(
        `<script>
          export default {
            name: 'Baz'
          }
          </script>
          <script setup>const a = 1</script>
          <template>{{ a }}</template>`,
        {
          filename: 'FooBar.vue',
        },
      )
      expect(content).not.toMatch(`name: 'FooBar'`)
      expect(content).toMatch(`name: 'Baz'`)
      assertCode(content)
    })

    test('do not overwrite manual name (call)', () => {
      const { content } = compile(
        `<script>
          import { defineComponent } from 'vue'
          export default defineComponent({
            name: 'Baz'
          })
          </script>
          <script setup>const a = 1</script>
          <template>{{ a }}</template>`,
        {
          filename: 'FooBar.vue',
        },
      )
      expect(content).not.toMatch(`name: 'FooBar'`)
      expect(content).toMatch(`name: 'Baz'`)
      assertCode(content)
    })
  })
})

describe('SFC genDefaultAs', () => {
  test('normal <script> only', () => {
    const { content } = compile(
      `<script>
      export default {}
      </script>`,
      {
        genDefaultAs: '_sfc_',
      },
    )
    expect(content).not.toMatch('export default')
    expect(content).toMatch(`const _sfc_ = {\n    __name: "anonymous"\n}`)
    assertCode(content)
  })

  test('normal <script> w/ cssVars', () => {
    const { content } = compile(
      `<script>
      export default {}
      </script>
      <style>
      .foo { color: v-bind(x) }
      </style>`,
      {
        genDefaultAs: '_sfc_',
      },
    )
    expect(content).not.toMatch('export default')
    expect(content).not.toMatch('__default__')
    expect(content).toMatch(`const _sfc_ = {\n    __name: "anonymous"\n}`)
    assertCode(content)
  })

  test('<script> + <script setup>', () => {
    const { content } = compile(
      `<script>
      export default {}
      </script>
      <script setup>
      const a = 1
      </script>`,
      {
        genDefaultAs: '_sfc_',
      },
    )
    expect(content).not.toMatch('export default')
    expect(content).toMatch(
      // Fervid never produces `Object.assign` because it assumes code downleveling is done by a bundler
      // `const _sfc_ = /*#__PURE__*/Object.assign(__default__`,
      `const _sfc_ = {`,
    )
    assertCode(content)
  })

  test('<script setup> only', () => {
    const { content } = compile(
      `<script setup>
      const a = 1
      </script>`,
      {
        genDefaultAs: '_sfc_',
      },
    )
    expect(content).not.toMatch('export default')
    expect(content).toMatch(`const _sfc_ = {\n    __name: "anonymous",\n    setup`)
    assertCode(content)
  })

  test('<script setup> only w/ ts', () => {
    const { content } = compile(
      `<script setup lang="ts">
      const a = 1
      </script>`,
      {
        genDefaultAs: '_sfc_',
      },
    )
    expect(content).not.toMatch('export default')
    // TODO https://github.com/phoenix-ru/fervid/issues/23
    // expect(content).toMatch(`const _sfc_ = /*#__PURE__*/_defineComponent(`)
    expect(content).toMatch(`const _sfc_ = _defineComponent({`)
    assertCode(content)
  })

  test('<script> + <script setup> w/ ts', () => {
    const { content } = compile(
      `<script lang="ts">
      export default {}
      </script>
      <script setup lang="ts">
      const a = 1
      </script>`,
      {
        genDefaultAs: '_sfc_',
      },
    )
    expect(content).not.toMatch('export default')
    expect(content).toMatch(
      // TODO https://github.com/phoenix-ru/fervid/issues/23
      // There is no need for spreading, because Fervid merges trivial objects
      // `const _sfc_ = /*#__PURE__*/_defineComponent({\n  ...__default__`,
      `const _sfc_ = _defineComponent({\n    __name:`,
    )
    assertCode(content)
  })

  // TODO implement TS-only macros
  // This is tested in Rust side
  // test('binding type for edge cases', () => {
  //   const { bindings } = compile(
  //     `<script setup lang="ts">
  //     import { toRef } from 'vue'
  //     const props = defineProps<{foo: string}>()
  //     const foo = toRef(() => props.foo)
  //     </script>`,
  //   )
  //   expect(bindings).toStrictEqual({
  //     toRef: BindingTypes.SETUP_CONST,
  //     props: BindingTypes.SETUP_REACTIVE_CONST,
  //     foo: BindingTypes.SETUP_REF,
  //   })
  // })

  // describe('parser plugins', () => {
    // Compiler never throws (only during panic)
    // test('import attributes', () => {
    //   const { content } = compile(`
    //     <script setup>
    //     import { foo } from './foo.js' with { type: 'foobar' }
    //     </script>
    //   `)
    //   assertCode(content)

    //   expect(() =>
    //     compile(`
    //   <script setup>
    //     import { foo } from './foo.js' assert { type: 'foobar' }
    //     </script>`),
    //   ).toThrow()
    // })

    // This is not supported
    // test('import attributes (user override for deprecated syntax)', () => {
    //   const { content } = compile(
    //     `
    //     <script setup>
    //     import { foo } from './foo.js' assert { type: 'foobar' }
    //     </script>
    //   `,
    //     {
    //       babelParserPlugins: [
    //         ['importAttributes', { deprecatedAssertSyntax: true }],
    //       ],
    //     },
    //   )
    //   assertCode(content)
    // })
  // })
})

function assertAwaitDetection(code: string, shouldAsync = true) {
  const { content, errors } = compile(`<script setup>${code}</script>`)
  expect(errors).toEqual([])
  // Keep context-restoration gap active while checking remaining output too
  if (shouldAsync) expect.soft(content).toMatch(`let __temp, __restore`)
  expect(content).toMatch(`${shouldAsync ? `async ` : ``}setup (`)
  if (!shouldAsync) expect(content).not.toMatch('async setup (')
  assertCode(content)
  return content
}
