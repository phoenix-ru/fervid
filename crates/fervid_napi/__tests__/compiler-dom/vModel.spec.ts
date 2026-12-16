import { describe, expect, test } from 'vitest'
import { compileTemplate } from '../template-utils'

// https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-dom/__tests__/transforms/vModel.spec.ts
// Source-to-render helper assertions; custom-element tag predicate unavailable in NAPI
describe('compiler: transform v-model', () => {
  test.each([
    ['simple expression', '<input v-model="model" />', '_vModelText'],
    ['simple expression for input (text)', '<input type="text" v-model="model" />', '_vModelText'],
    ['simple expression for input (radio)', '<input type="radio" v-model="model" />', '_vModelRadio'],
    ['simple expression for input (checkbox)', '<input type="checkbox" v-model="model" />', '_vModelCheckbox'],
    ['simple expression for input (dynamic type)', '<input :type="foo" v-model="model" />', '_vModelDynamic'],
    // https://github.com/vuejs/core/issues/13169
    [
      'input with v-bind shorthand type after v-model should use dynamic model',
      '<input v-model="model" :type/>',
      '_vModelDynamic',
    ],
  ])('%s', (_name, source, helper) => {
    const { code, errors } = compileTemplate(source)
    expect(code).toMatchSnapshot()
    expect(errors).toHaveLength(0)
    expect(code).toContain(helper)
  })

  test('input w/ dynamic v-bind', () => {
    const root = compileTemplate('<input v-bind="obj" v-model="model" />')
    expect(root.code).toMatchSnapshot()
    expect(root.code).toContain('_vModelDynamic')
    const root2 = compileTemplate('<input v-bind:[key]="val" v-model="model" />')
    expect(root2.code).toMatchSnapshot()
    expect(root2.code).toContain('_vModelDynamic')
  })

  test('simple expression for select', () => {
    const { code } = compileTemplate('<select v-model="model" />')
    expect(code).toContain('_vModelSelect')
    expect(code).toMatchSnapshot()
  })

  test('simple expression for textarea', () => {
    const { code, errors } = compileTemplate('<textarea v-model="model" />')
    expect(errors).toEqual([])
    expect(code).toContain('_vModelText')
    expect(code).not.toContain('</template>')
    expect(code).toMatchSnapshot()
  })

  describe('errors', () => {
    test('plain elements with argument', () => {
      const { errors } = compileTemplate('<input v-model:value="model" />')
      expect(errors).toEqual(
        expect.arrayContaining([expect.objectContaining({ message: expect.stringContaining('VModelArgOnElement') })]),
      )
    })
    test('invalid element', () => {
      const { errors } = compileTemplate('<span v-model="model" />')
      expect(errors).toEqual(
        expect.arrayContaining([
          expect.objectContaining({ message: expect.stringContaining('VModelOnInvalidElement') }),
        ]),
      )
    })
    // "should allow usage on custom element" requires Vue's isCustomElement(tag)
    // Native isCustomElement marks the SFC itself, not tags; leave predicate case to Rust
    test('should raise error if used file input element', () => {
      const { errors } = compileTemplate(`<input type="file" v-model="test"/>`)
      expect(errors).toEqual(
        expect.arrayContaining([
          expect.objectContaining({ message: expect.stringContaining('VModelOnFileInputElement') }),
        ]),
      )
    })
    test('should error on dynamic value binding alongside v-model', () => {
      const { errors } = compileTemplate(`<input v-model="test" :value="test" />`)
      expect(errors).toEqual(
        expect.arrayContaining([
          expect.objectContaining({ message: expect.stringContaining('VModelUnnecessaryValue') }),
        ]),
      )
    })
    // https://github.com/vuejs/core/issues/3596
    test('should NOT error on static value binding alongside v-model', () => {
      expect(compileTemplate(`<input v-model="test" value="test" />`).errors).toHaveLength(0)
    })
  })

  describe('modifiers', () => {
    test.each(['number', 'trim', 'lazy'])('.%s', (modifier) => {
      const { code } = compileTemplate(`<input  v-model.${modifier}="model" />`)
      expect(code).toMatchSnapshot()
      expect(code).toContain(`${modifier}: true`)
    })
  })
})
