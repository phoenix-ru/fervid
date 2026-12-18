import { describe, expect, test, vi } from 'vitest'
import { checkTemplate, compileTemplateIsolated } from '../template-utils'

// https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-core/__tests__/transforms/vSlot.spec.ts
// Fervid prefixes context identifiers without a prefixIdentifiers option
describe('compiler: transform component slots', () => {
  test('implicit default slot', async () => {
    await checkTemplate(`<Comp><div/></Comp>`, { prefixIdentifiers: true })
  })
  test('on-component default slot', async () => {
    await checkTemplate(`<Comp v-slot="{ foo }">{{ foo }}{{ bar }}</Comp>`, { prefixIdentifiers: true })
  })
  test('on component named slot', async () => {
    await checkTemplate(`<Comp v-slot:named="{ foo }">{{ foo }}{{ bar }}</Comp>`, { prefixIdentifiers: true })
  })
  test('template named slots', async () => {
    await checkTemplate(
      `<Comp>
        <template v-slot:one="{ foo }">
          {{ foo }}{{ bar }}
        </template>
        <template #two="{ bar }">
          {{ foo }}{{ bar }}
        </template>
      </Comp>`,
      { prefixIdentifiers: true },
    )
  })
  test('on component dynamically named slot', async () => {
    await checkTemplate(`<Comp v-slot:[named]="{ foo }">{{ foo }}{{ bar }}</Comp>`, { prefixIdentifiers: true })
  })
  test('named slots w/ implicit default slot', async () => {
    await checkTemplate(`<Comp>
        <template #one>foo</template>bar<span/>
      </Comp>`)
  })
  test('named slots w/ implicit default slot containing non-breaking space', async () => {
    await checkTemplate(`<Comp>
        \u00a0
        <template #one>foo</template>
      </Comp>`)
  })
  test('dynamically named slots', async () => {
    await checkTemplate(
      `<Comp>
        <template v-slot:[one]="{ foo }">
          {{ foo }}{{ bar }}
        </template>
        <template #[two]="{ bar }">
          {{ foo }}{{ bar }}
        </template>
      </Comp>`,
      { prefixIdentifiers: true },
    )
  })
  test('nested slots scoping', async () => {
    await checkTemplate(
      `<Comp>
        <template #default="{ foo }">
          <Inner v-slot="{ bar }">
            {{ foo }}{{ bar }}{{ baz }}
          </Inner>
          {{ foo }}{{ bar }}{{ baz }}
        </template>
      </Comp>`,
      { prefixIdentifiers: true },
    )
  })
  test('should force dynamic when inside v-for', async () => {
    // Upstream's non-prefix case forces dynamic; native only supports prefix mode
    await checkTemplate(`<div v-for="i in list">
        <Comp v-slot="bar">foo</Comp>
      </div>`)
  })
  test('should only force dynamic slots when actually using scope vars w/ prefixIdentifiers: true', async () => {
    for (const source of [
      `<div v-for="i in list">
        <Comp v-slot="bar">foo</Comp>
      </div>`,
      `<div v-for="i in list">
        <Comp v-slot="bar">{{ i }}</Comp>
      </div>`,
      `<Comp v-slot="foo">
        <Comp v-slot="bar">{{ bar }}</Comp>
      </Comp>`,
      `<Comp v-slot="foo">
        <Comp v-slot="bar">{{ foo }}</Comp>
      </Comp>`,
      `<div v-for="i in list">
        <Comp v-slot="bar"><button @click="fn(i)" /></Comp>
      </div>`,
      `<div v-for="i in list">
        <Comp v-slot="bar"><button @click="fn()" /></Comp>
      </div>`,
      `<div v-for="i in list">
        <Comp :i="i">foo</Comp>
      </div>`,
      `<div v-for="i in list">
        <Comp v-slot="{ value = i }"><button @click="fn()" /></Comp>
      </div>`,
      `<div v-for="i in list">
        <Comp v-slot:[i]><button @click="fn()" /></Comp>
      </div>`,
    ])
      await checkTemplate(source, { prefixIdentifiers: true })
  })
  test('named slot with v-if', async () => {
    await checkTemplate(`<Comp>
        <template #one v-if="ok">hello</template>
      </Comp>`)
  })
  test('named slot with v-if + prefixIdentifiers: true', async () => {
    await checkTemplate(
      `<Comp>
        <template #one="props" v-if="ok">{{ props }}</template>
      </Comp>`,
      { prefixIdentifiers: true },
    )
  })
  test('named slot with v-if + v-else-if + v-else', async () => {
    await checkTemplate(`<Comp>
        <template #one v-if="ok">foo</template>
        <template #two="props" v-else-if="orNot">bar</template>
        <template #one v-else>baz</template>
      </Comp>`)
  })
  test('named slot with v-for w/ prefixIdentifiers: true', async () => {
    await checkTemplate(
      `<Comp>
        <template v-for="name in list" #[name]>{{ name }}</template>
      </Comp>`,
      { prefixIdentifiers: true },
    )
  })
  test('<slot> tag only', async () => {
    await checkTemplate(`<Comp><slot/></Comp>`)
  })
  test('<slot> tag w/ v-if', async () => {
    await checkTemplate(`<Comp><slot v-if="ok"/></Comp>`)
  })
  test('<slot> tag w/ v-for', async () => {
    await checkTemplate(`<Comp><slot v-for="a in b"/></Comp>`)
  })
  test('<slot> tag w/ template', async () => {
    await checkTemplate(`<Comp><template #default><slot/></template></Comp>`)
  })
  test('<slot w/ nested component>', async () => {
    await checkTemplate(`<Comp><Comp><slot/></Comp></Comp>`)
  })
  test('consistent behavior of @xxx:modelValue and @xxx:model-value', async () => {
    await checkTemplate(`<div><slot @foo:modelValue="handler" /></div>`)
    await checkTemplate(`<div><slot @foo:model-Value="handler" /></div>`)
  })

  describe('errors', () => {
    test('error on extraneous children w/ named default slot', () => {
      const source = `<Comp><template #default>foo</template>bar</Comp>`
      checkError(source, 'VSlotExtraneousDefaultSlotChildren', 'bar')
    })
    test('error on duplicated slot names', () => {
      const source = `<Comp><template #foo></template><template #foo></template></Comp>`
      checkError(source, 'VSlotDuplicateSlotNames', '#foo', source.lastIndexOf('#foo'))
    })
    test('error on invalid mixed slot usage', () => {
      const source = `<Comp v-slot="foo"><template #foo></template></Comp>`
      checkError(source, 'VSlotMixedSlotUsage', '#foo')
    })
    test('error on v-slot usage on plain elements', () => {
      const source = `<div v-slot/>`
      checkError(source, 'VSlotMisplaced', 'v-slot')
    })
  })

  // Native has no whitespace-preservation control
  describe.skip(`with whitespace: 'preserve'`, () => {
    test('named default slot + implicit whitespace content', async () => {
      await checkTemplate(
        `
      <Comp>
        <template #header> Header </template>
        <template #default> Default </template>
      </Comp>
      `,
        { whitespace: 'preserve' },
      )
    })
    test('implicit default slot', async () => {
      await checkTemplate(
        `
      <Comp>
        <template #header> Header </template>
        <p/>
      </Comp>
      `,
        { whitespace: 'preserve' },
      )
    })
    test('should not generate whitespace only default slot', async () => {
      await checkTemplate(
        `
      <Comp>
        <template #header> Header </template>
        <template #footer> Footer </template>
      </Comp>
      `,
        { whitespace: 'preserve' },
      )
    })
    test('implicit default slot with non-breaking space', async () => {
      await checkTemplate(
        `
      <Comp>
        &nbsp;
        <template #header> Header </template>
      </Comp>
      `,
        { whitespace: 'preserve' },
      )
    })
    test('named slot with v-if + v-else', async () => {
      await checkTemplate(
        `
        <Comp>
          <template #one v-if="ok">foo</template>
          <template #two v-else>baz</template>
        </Comp>
      `,
        { whitespace: 'preserve' },
      )
    })
    test('named slot with v-if + v-else and comments', async () => {
      await checkTemplate(
        `
        <Comp>
          <template #one v-if="ok">foo</template>
          <!-- start -->

          <!-- end -->
          <template #two v-else>baz</template>
        </Comp>
      `,
        { transformText: true, whitespace: 'preserve' },
      )
    })
  })
})

function checkError(source: string, kind: string, text: string, index = source.indexOf(text)) {
  const onError = vi.fn()
  const { errors } = compileTemplateIsolated(source, { onError })
  const bytes = Buffer.from(source)
  // Native spans are one-based byte ranges and include the SFC wrapper
  const offset = '<template>'.length + 1
  const locatedErrors = errors.map(({ message, lo, hi }) => ({
    message,
    start: lo - offset,
    text: lo >= offset ? bytes.subarray(lo - offset, hi - offset).toString() : undefined,
  }))
  expect(locatedErrors).toContainEqual({
    message: expect.stringContaining(kind),
    start: Buffer.byteLength(source.slice(0, index)),
    text,
  })
}
