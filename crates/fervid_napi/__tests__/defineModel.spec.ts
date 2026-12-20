import { BindingTypes } from '..'
import { assertCode, compile } from './utils'
import { describe, expect, test } from 'vitest'

describe('defineModel()', () => {
  test('basic usage', () => {
    const { content, bindings } = compile(
      `
      <script setup>
      const modelValue = defineModel({ required: true })
      const c = defineModel('count')
      const toString = defineModel('toString', { type: Function })
      </script>
      `,
      { outputSetupBindings: true },
    )
    assertCode(content)
    expect(content).toMatch('props: {')
    expect(content).toMatch(`"modelValue": {
            required: true
        },`)
    expect(content).toMatch(`'count': {},`)
    expect(content).toMatch(`'toString': {
            type: Function
        }`)
    expect(content).toMatch(
      `emits: [
        "update:modelValue",
        "update:count",
        "update:toString"
    ],`,
    )
    expect(content).toMatch(`const modelValue = _useModel(__props, "modelValue")`)
    expect(content).toMatch(`const c = _useModel(__props, 'count')`)
    expect(content).toMatch(`const toString = _useModel(__props, 'toString')`)
    expect(content).toMatch(`return {
            modelValue,
            c,
            toString
        }`)
    expect(content).not.toMatch('defineModel')

    expect(bindings).toStrictEqual({
      modelValue: BindingTypes.SETUP_REF,
      count: BindingTypes.PROPS,
      c: BindingTypes.SETUP_REF,
      toString: BindingTypes.SETUP_REF,
    })
  })

  test('w/ defineProps and defineEmits', () => {
    const { content, bindings } = compile(
      `
      <script setup>
      defineProps({ foo: String })
      defineEmits(['change'])
      const count = defineModel({ default: 0 })
      </script>
    `,
      { outputSetupBindings: true },
    )
    assertCode(content)
    // The official compiler uses `mergeModels` which is not smart.
    // Fervid goes 1 step further and merges objects during compilation.
    expect(content).toMatch(`props: {
        foo: String,
        "modelValue": {
            default: 0
        },
        "modelModifiers": {}
    }`)
    expect(content).toMatch(`const count = _useModel(__props, "modelValue")`)
    expect(content).not.toMatch('defineModel')
    expect(bindings).toStrictEqual({
      count: BindingTypes.SETUP_REF,
      foo: BindingTypes.PROPS,
      modelValue: BindingTypes.PROPS,
    })
  })

  test('w/ array props', () => {
    const { content, bindings } = compile(
      `
      <script setup>
      defineProps(['foo', 'bar'])
      const count = defineModel('count')
      </script>
    `,
      { outputSetupBindings: true },
    )
    assertCode(content)
    // TODO Also merge arrays into objects (refer to `_mergeModels` implementation)
    expect(content).toMatch(`props: _mergeModels([
        'foo',
        'bar'
    ], {
        'count': {},
        "countModifiers": {}
    })`)
    expect(content).toMatch(`const count = _useModel(__props, 'count')`)
    expect(content).not.toMatch('defineModel')
    expect(bindings).toStrictEqual({
      foo: BindingTypes.PROPS,
      bar: BindingTypes.PROPS,
      count: BindingTypes.SETUP_REF,
    })
  })

  test('w/ types, basic usage', () => {
    const { content, bindings } = compile(
      `
      <script setup lang="ts">
      const modelValue = defineModel<boolean | string>()
      const count = defineModel<number>('count')
      const disabled = defineModel<number>('disabled', { required: false })
      const any = defineModel<any | boolean>('any')
      </script>
      `,
      { outputSetupBindings: true },
    )
    assertCode(content)
    expect(content).toMatch(`"modelValue": {
            type: [
                String,
                Boolean
            ]
        }`)
    expect(content).toMatch('"modelModifiers": {}')
    expect(content).toMatch(`'count': {
            type: Number
        }`)
    expect(content).toMatch(
      `'disabled': {
            required: false,
            type: Number
        }`,
    )
    expect(content).toMatch(`'any': {
            type: Boolean,
            skipCheck: true
        }`)
    expect(content).toMatch(
      `emits: [
        "update:modelValue",
        "update:count",
        "update:disabled",
        "update:any"
    ]`,
    )

    expect(content).toMatch(`const modelValue = _useModel<boolean | string>(__props, "modelValue")`)
    expect(content).toMatch(`const count = _useModel<number>(__props, 'count')`)
    expect(content).toMatch(`const disabled = _useModel<number>(__props, 'disabled')`)
    expect(content).toMatch(`const any = _useModel<any | boolean>(__props, 'any')`)

    expect(bindings).toStrictEqual({
      modelValue: BindingTypes.SETUP_REF,
      count: BindingTypes.SETUP_REF,
      disabled: BindingTypes.SETUP_REF,
      any: BindingTypes.SETUP_REF,
    })
  })

  test('w/ types, production mode', () => {
    const { content, bindings } = compile(
      `
      <script setup lang="ts">
      const modelValue = defineModel<boolean>()
      const fn = defineModel<() => void>('fn')
      const fnWithDefault = defineModel<() => void>('fnWithDefault', { default: () => null })
      const str = defineModel<string>('str')
      const optional = defineModel<string>('optional', { required: false })
      </script>
      `,
      { isProd: true, outputSetupBindings: true },
    )
    assertCode(content)
    expect(content).toMatch(`"modelValue": {
            type: Boolean
        }`)
    expect(content).toMatch(`'fn': {}`)
    expect(content).toMatch(
      `'fnWithDefault': {
            default: ()=>null,
            type: Function
        },`,
    )
    expect(content).toMatch(`'str': {}`)
    expect(content).toMatch(`'optional': {
            required: false
        }`)
    expect(content).toMatch(
      `emits: [
        "update:modelValue",
        "update:fn",
        "update:fnWithDefault",
        "update:str",
        "update:optional"
    ]`,
    )
    expect(content).toMatch(`const modelValue = _useModel<boolean>(__props, "modelValue")`)
    expect(content).toMatch(`const fn = _useModel<() => void>(__props, 'fn')`)
    expect(content).toMatch(`const str = _useModel<string>(__props, 'str')`)
    expect(bindings).toStrictEqual({
      modelValue: BindingTypes.SETUP_REF,
      fn: BindingTypes.SETUP_REF,
      fnWithDefault: BindingTypes.SETUP_REF,
      str: BindingTypes.SETUP_REF,
      optional: BindingTypes.SETUP_REF,
    })
  })

  test('w/ types, production mode, boolean + multiple types', () => {
    const { content } = compile(
      `
      <script setup lang="ts">
      const modelValue = defineModel<boolean | string | {}>()
      </script>
      `,
      { isProd: true },
    )
    assertCode(content)
    expect(content).toMatch(`"modelValue": {
            type: [
                String,
                Boolean,
                Object
            ]
        }`)
  })

  test('w/ types, production mode, function + runtime opts + multiple types', () => {
    const { content } = compile(
      `
      <script setup lang="ts">
      const modelValue = defineModel<number | (() => number)>({ default: () => 1 })
      </script>
      `,
      { isProd: true },
    )
    assertCode(content)
    expect(content).toMatch(
      `"modelValue": {
            default: ()=>1,
            type: [
                Number,
                Function
            ]
        }`,
    )
  })

  test('get / set transformers', () => {
    const { content } = compile(
      `
      <script setup lang="ts">
      const modelValue = defineModel({
        get(v) { return v - 1 },
        set: (v) => { return v + 1 },
        required: true
      })
      </script>
      `,
    )
    assertCode(content)
    expect(content).toMatch(/"modelValue": {\s+required: true,?\s+}/m)
    expect(content).toMatch(
      `_useModel(__props, "modelValue", {
            get (v) {
                return v - 1;
            },
            set: (v)=>{
                return v + 1;
            }
        })`,
    )

    const { content: content2 } = compile(
      `
      <script setup lang="ts">
      const modelValue = defineModel({
        default: 0,
        get(v) { return v - 1 },
        required: true,
        set: (v) => { return v + 1 },
      })
      </script>
      `,
    )
    assertCode(content2)
    expect(content2).toMatch(/"modelValue": {\s+default: 0,\s+required: true,?\s+}/m)
    expect(content2).toMatch(
      `_useModel(__props, "modelValue", {
            get (v) {
                return v - 1;
            },
            set: (v)=>{
                return v + 1;
            }
        })`,
    )
  })

  // Active props-destructure case ported above
  // test('usage w/ props destructure', () => {
  //   const { content } = compile(
  //     `
  //     <script setup lang="ts">
  //     const { x } = defineProps<{ x: number }>()
  //     const modelValue = defineModel({
  //       set: (v) => { return v + x }
  //     })
  //     </script>
  //     `,
  //     { propsDestructure: true },
  //   )
  //   assertCode(content)
  //   expect(content).toMatch(`set: (v) => { return v + __props.x }`)
  // })

  test('w/ Boolean And Function types, production mode', () => {
    const { content, bindings } = compile(
      `
      <script setup lang="ts">
      const modelValue = defineModel<boolean | string>()
      </script>
      `,
      { isProd: true, outputSetupBindings: true },
    )
    assertCode(content)
    expect(content).toMatch(`"modelValue": {
            type: [
                String,
                Boolean
            ]
        }`)
    expect(content).toMatch(`emits: [
        "update:modelValue"
    ]`)
    expect(content).toMatch(`const modelValue = _useModel<boolean | string>(__props, "modelValue")`)
    expect(bindings).toStrictEqual({
      modelValue: BindingTypes.SETUP_REF,
    })
  })

  test('error on duplicate model name: default', () => {
    const { errors } = compile(
      `
      <script setup lang="ts">
      const model1 = defineModel()
      const model2 = defineModel()
      </script>
      `,
    )

    expect(errors.length).toBe(1)
    expect(errors[0].message).toMatch('DuplicateDefineModelName')
  })

  test('error on duplicate model name: user', () => {
    const { errors } = compile(
      `
      <script setup lang="ts">
      const model1 = defineModel('foo')
      const model2 = defineModel('foo')
      </script>
      `,
    )

    expect(errors.length).toBe(1)
    expect(errors[0].message).toMatch('DuplicateDefineModelName')
  })
  // Cases ported from https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/__tests__/compileScript/defineModel.spec.ts
  test('w/ template literal name', () => {
    const { content, bindings, errors } = compile(
      `
      <script setup>
      const x = defineModel(\`x\`, { default: 100 })
      const y = defineModel(\`y\`, { default: 200 })
      </script>
      `,
      { outputSetupBindings: true },
    )
    assertCode(content)
    expect.soft(errors).toEqual([])
    expect.soft(content).toMatch('"x": {\n            default: 100\n        },')
    expect.soft(content).toMatch('"y": {\n            default: 200\n        },')
    expect.soft(content).toMatch('emits: [\n        "update:x",\n        "update:y"\n    ],')
    expect.soft(content).toMatch('const x = _useModel(__props, "x")')
    expect.soft(content).toMatch('const y = _useModel(__props, "y")')
    expect.soft(content).not.toMatch('defineModel')
    expect(bindings).toStrictEqual({ x: BindingTypes.SETUP_REF, y: BindingTypes.SETUP_REF })
  })

  test('w/ template literal name with expressions falls back to modelValue', () => {
    const { content } = compile(`
      <script setup>
      const name = 'x'
      const m = defineModel(\`\${name}\`)
      </script>
      `)
    assertCode(content)
    expect(content).toMatch('"modelValue":')
    expect(content).toMatch('_useModel(__props, "modelValue",')
  })

  test('w/ types, production mode, generic type alias w/ default type parameter', () => {
    const { content } = compile(
      `<script setup lang="ts">
type Flag<T = boolean> = T
type Model<T = boolean> = { value: T }
const flag = defineModel<Flag>('flag')
const checked = defineModel<Model['value']>('checked')
</script>`,
      { isProd: true },
    )
    assertCode(content)
    expect.soft(content).toMatch("'flag': {\n            type: Boolean\n        }")
    expect(content).toMatch("'checked': {\n            type: Boolean\n        }")
  })

  test('usage w/ props destructure', () => {
    const { content } = compile(
      `
      <script setup lang="ts">
      const { x } = defineProps<{ x: number }>()
      const modelValue = defineModel({
        set: (v) => { return v + x }
      })
      </script>
      `,
      { propsDestructure: true },
    )
    assertCode(content)
    expect(content).toMatch(`set: (v)=>{\n                return v + __props.x;\n            }`)
  })

  // https://github.com/vuejs/core/issues/15602
  test('w/ props destructure, prop option referencing a destructured prop', () => {
    const source = `
      <script setup lang="ts">
      const { x } = defineProps<{ x?: number }>()
      const modelValue = defineModel({
        default: () => x
      })
      </script>
      `
    const { errors } = compile(source, { propsDestructure: true })
    const start = Buffer.byteLength(source.slice(0, source.indexOf('() => x') + '() => '.length))

    expect(errors).toEqual([
      expect.objectContaining({
        message: expect.stringContaining('HoistedMacroReferencesSetupLocal { macro_name: "defineModel" }'),
        lo: start + 1,
        hi: start + 2,
      }),
    ])
  })

  test('w/ props destructure, default factory using the props argument', () => {
    const { content, errors } = compile(
      `
      <script setup lang="ts">
      const { x } = defineProps<{ x?: number }>()
      const modelValue = defineModel({
        default: props => props.x
      })
      </script>
      `,
      { propsDestructure: true },
    )
    assertCode(content)
    expect(errors).toEqual([])
    expect(content).toMatch(`default: (props)=>props.x`)
  })

  test('w/ props destructure, local shadowing a destructured prop', () => {
    const { content, errors } = compile(
      `
      <script setup lang="ts">
      const { x } = defineProps<{ x?: number }>()
      const modelValue = defineModel({
        default: () => { const x = 1; return x }
      })
      </script>
      `,
      { propsDestructure: true },
    )
    assertCode(content)
    expect(errors).toEqual([])
    expect(content).toMatch(`default: ()=>{\n                const x = 1;\n                return x;\n            }`)
  })

  test('w/ props destructure, nested var shadowing a destructured prop', () => {
    const { content, errors } = compile(
      `
      <script setup lang="ts">
      const { x } = defineProps<{ x?: number }>()
      const modelValue = defineModel({
        default: () => {
          if (true) {
            var x = 1
          }
          return x
        }
      })
      </script>
      `,
      { propsDestructure: true },
    )
    assertCode(content)
    expect(errors).toEqual([])
    expect(content).toMatch(`return x`)
  })

  test('v-model on model prop name should hint at the returned ref', () => {
    const { errors } = compile(
      `
        <script setup lang="ts">
        defineModel<boolean>('submitting')
        </script>
        <template>
          <Comp v-model="submitting" />
        </template>
        `,
      { inlineTemplate: true },
    )
    // Native representation differs from Vue's user-facing returned-ref hint
    expect(errors).toEqual(
      expect.arrayContaining([expect.objectContaining({ message: expect.stringContaining('kind: VModelOnProps') })]),
    )
  })
})
