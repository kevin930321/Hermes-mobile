/**
 * The official Webapp on a phone, as the visual reference for Hermes Mobile.
 *
 * Copied into the upstream checkout's apps/desktop/e2e/core/ by .github/workflows/webapp-reference.yml
 * and run with the upstream core harness: a sandbox gateway serving the built Webapp renderer to
 * Chromium at Android phone geometry (412x915, DPR 2.625 = 1080x2400 px), the model scripted.
 * Every screen is saved as a PNG plus a JSON of the computed styles and boxes of what is on it.
 */

import * as fs from 'node:fs'
import * as path from 'node:path'

import { type Browser, expect, type Page, test } from '@playwright/test'

import { seedUiPreferences } from '../ui-preferences-seed'

import { composer, type CoreSandbox, webappLaunchLink, withWebapp } from './harness'
import type { ScriptedProvider } from './provider'

const OUT = process.env.REF_OUT || path.resolve('reference-out')

const GUIDANCE_SEEN = {
  checkIn: 'dismissed',
  firstTimeSplash: 'seen',
  renameSplash: 'not_applicable',
  usageStatsOffer: 'cleared'
} as const

const nonce = Math.random().toString(36).slice(2, 8).replace(/[^a-z0-9]/g, 'x').padEnd(4, 'q')
const U = (n: number) => `U${n}-ref${nonce}`

const REPLY = [
  'Here is where the launch stands.\n\n',
  '## Milestones\n\n',
  '1. **Unified navigation** – the global rail ships with split panes.\n',
  '2. **Per-agent workspaces** – projects sync with `projects.db`.\n',
  '3. **Classic recovery** – one toggle under **Settings → Appearance**.\n\n',
  '| Area | Owner | Status | Done |\n|:---|:---|:---|---:|\n',
  '| Global rail | Mika | **Shipped** | 100% |\n| Split panes | Jo | In review | 80% |\n| `projects.db` sync | 小林 | Blocked on the migration script | 35% |\n\n',
  '```bash\ncat docs/launch/q4-checklist.md | head -20\n```\n\n',
  '> Next: review the migration script with Jo.\n'
]

async function dump(page: Page, name: string): Promise<void> {
  fs.mkdirSync(OUT, { recursive: true })
  await page.screenshot({ path: path.join(OUT, `${name}.png`) })
  const boxes = await page.evaluate(() => {
    const out: Record<string, unknown>[] = []
    const seen = new Set<Element>()
    const pick = document.querySelectorAll(
      '[data-slot], [data-testid], [role], button, a, h1, h2, h3, h4, p, li, td, th, pre, code, input, textarea, [contenteditable], svg, img, span, div'
    )
    for (const el of Array.from(pick)) {
      if (seen.has(el)) continue
      seen.add(el)
      const r = el.getBoundingClientRect()
      if (r.width < 1 || r.height < 1 || r.bottom < 0 || r.top > window.innerHeight || r.right < 0 || r.left > window.innerWidth) continue
      const cs = getComputedStyle(el)
      if (cs.visibility === 'hidden' || cs.opacity === '0') continue
      const own = Array.from(el.childNodes).filter(n => n.nodeType === 3).map(n => n.textContent || '').join('').trim()
      const painted =
        own !== '' ||
        cs.backgroundColor !== 'rgba(0, 0, 0, 0)' ||
        cs.backgroundImage !== 'none' ||
        cs.borderTopWidth !== '0px' ||
        cs.boxShadow !== 'none' ||
        el.hasAttribute('data-slot') ||
        el.tagName === 'svg' ||
        el.tagName === 'IMG'
      if (!painted) continue
      out.push({
        tag: el.tagName.toLowerCase(),
        slot: el.getAttribute('data-slot'),
        testid: el.getAttribute('data-testid'),
        role: el.getAttribute('role'),
        label: el.getAttribute('aria-label'),
        cls: (el.getAttribute('class') || '').slice(0, 160),
        text: own.slice(0, 80),
        box: [Math.round(r.x * 10) / 10, Math.round(r.y * 10) / 10, Math.round(r.width * 10) / 10, Math.round(r.height * 10) / 10],
        font: `${cs.fontWeight} ${cs.fontSize}/${cs.lineHeight} ${cs.fontFamily.split(',')[0]}`,
        ls: cs.letterSpacing,
        color: cs.color,
        bg: cs.backgroundColor !== 'rgba(0, 0, 0, 0)' ? cs.backgroundColor : undefined,
        bgImage: cs.backgroundImage !== 'none' ? cs.backgroundImage.slice(0, 200) : undefined,
        border: cs.borderTopWidth !== '0px' ? `${cs.borderTopWidth} ${cs.borderTopStyle} ${cs.borderTopColor}` : undefined,
        radius: cs.borderRadius !== '0px' ? cs.borderRadius : undefined,
        pad: cs.padding !== '0px' ? cs.padding : undefined,
        shadow: cs.boxShadow !== 'none' ? cs.boxShadow : undefined,
        opacity: cs.opacity !== '1' ? cs.opacity : undefined,
        backdrop: (cs as any).backdropFilter && (cs as any).backdropFilter !== 'none' ? (cs as any).backdropFilter : undefined
      })
    }
    return out
  })
  fs.writeFileSync(path.join(OUT, `${name}.json`), JSON.stringify(boxes, null, 1))
  // The design tokens as this screen resolves them.
  const tokens = await page.evaluate(() => {
    const cs = getComputedStyle(document.documentElement)
    const out: Record<string, string> = {}
    for (const sheet of Array.from(document.styleSheets)) {
      let rules: CSSRuleList
      try {
        rules = sheet.cssRules
      } catch {
        continue
      }
      for (const rule of Array.from(rules)) {
        const style = (rule as CSSStyleRule).style
        if (!style) continue
        for (let i = 0; i < style.length; i++) {
          const name = style[i]
          if (name.startsWith('--') && !(name in out)) out[name] = cs.getPropertyValue(name).trim()
        }
      }
    }
    return out
  })
  fs.writeFileSync(path.join(OUT, `${name}.tokens.json`), JSON.stringify(tokens, null, 1))
}

async function labels(page: Page, name: string): Promise<void> {
  const list = await page.evaluate(() =>
    Array.from(document.querySelectorAll('button, [role=button], [role=menuitem], [role=tab], a'))
      .filter(el => {
        const r = el.getBoundingClientRect()
        return r.width > 0 && r.height > 0
      })
      .map(el => `${el.getAttribute('aria-label') || ''} | ${(el.textContent || '').trim().slice(0, 40)} | ${el.getAttribute('data-testid') || ''} | ${el.getAttribute('data-slot') || ''}`)
  )
  fs.writeFileSync(path.join(OUT, `${name}.buttons.txt`), list.join('\n'))
}

async function tryClick(page: Page, candidates: RegExp[]): Promise<boolean> {
  for (const name of candidates) {
    const button = page.getByRole('button', { name }).filter({ visible: true }).first()
    if (await button.count()) {
      await button.click({ timeout: 5000 }).catch(() => undefined)
      await page.waitForTimeout(900)
      return true
    }
  }
  return false
}

/** Type into the composer and press its send button (Enter may mean a new line on a phone). */
async function sendPhone(page: Page, text: string): Promise<void> {
  const box = composer(page)
  await box.click()
  await box.fill(text)
  await expect(box).toContainText(text.slice(0, 12))
  await labels(page, 'composer-typed')
  const button = page.getByRole('button', { name: /^(send|submit)/i }).filter({ visible: true }).first()
  if (await button.count()) {
    await button.click()
  } else {
    await box.press('Enter')
  }
  await expect.poll(async () => ((await box.textContent()) ?? '').includes(text.slice(0, 12)), { timeout: 30_000 }).toBe(false)
}

async function openPhone(browser: Browser, sandbox: CoreSandbox, scheme: 'dark' | 'light'): Promise<Page> {
  const context = await browser.newContext({
    colorScheme: scheme,
    hasTouch: true,
    isMobile: true,
    viewport: { width: 412, height: 915 },
    deviceScaleFactor: 2.625,
    reducedMotion: 'reduce'
  })
  await context.addInitScript(() => {
    localStorage.setItem('hermes:update-toast-snooze-until', String(Date.now() + 86_400_000))
  })
  const page = await context.newPage()
  await page.goto(webappLaunchLink(sandbox))
  await expect(composer(page)).toBeVisible({ timeout: 120_000 })
  await page.waitForTimeout(2500)
  return page
}

async function journey(page: Page, provider: ScriptedProvider, scheme: string, first: boolean, chatUrl: { value: string }) {
  const p = (n: string) => `${scheme}-${n}`
  await dump(page, p('01-new-chat'))
  await labels(page, p('01-new-chat'))

  await openSheet(page, p('02-sidebar'))

  // The View menu (Settings and the rest).
  if (await tryClick(page, [/^View$/])) {
    await dump(page, p('03-view-menu'))
    await labels(page, p('03-view-menu'))
    await page.keyboard.press('Escape')
    await page.waitForTimeout(500)
  }

  if (first) {
    provider.script(U(1), [
      {
        reasoning: ['The checklist lives under docs/launch; read it before answering.'],
        text: ['Let me look at the launch checklist first.'],
        toolCalls: [{ name: 'terminal', args: { command: 'ls -la docs/launch' } }]
      },
      { text: REPLY }
    ])
    await sendPhone(page, `${U(1)} Outline the key milestones for the Q4 launch`)
    await expect(page.getByText('Blocked on the migration script').first()).toBeVisible({ timeout: 120_000 })
    await page.waitForTimeout(2500)
    chatUrl.value = page.url()
  } else if (chatUrl.value) {
    await page.goto(chatUrl.value)
    await expect(page.getByText('Blocked on the migration script').first()).toBeVisible({ timeout: 120_000 })
    await page.waitForTimeout(2500)
  }

  await openSheet(page, p('16-sidebar-with-chat'))
  const viewport = page.locator('[data-slot="aui_thread-viewport"]').filter({ visible: true }).first()
  await dump(page, p('10-conversation-end'))
  await labels(page, p('10-conversation-end'))
  await viewport.evaluate(el => el.scrollTo({ top: 0 })).catch(() => undefined)
  await page.waitForTimeout(700)
  await dump(page, p('11-conversation-top'))

  const worked = page.getByText(/Worked for|Working/).first()
  if (await worked.count()) {
    await worked.click().catch(() => undefined)
    await page.waitForTimeout(900)
    await dump(page, p('12-work-open'))
  }

  await viewport.evaluate(el => el.scrollTo({ top: el.scrollHeight })).catch(() => undefined)
  await page.waitForTimeout(700)
  if (await tryClick(page, [/^More options$/i, /more/i])) {
    await dump(page, p('13-more-options'))
    await labels(page, p('13-more-options'))
    const items = page.getByRole('menuitem').filter({ visible: true })
    const count = await items.count()
    for (let i = 0; i < Math.min(count, 3); i++) {
      const item = items.nth(i)
      const text = ((await item.textContent()) || '').trim().slice(0, 20).replace(/[^a-z0-9]+/gi, '-')
      await item.hover().catch(() => undefined)
      await item.click().catch(() => undefined)
      await page.waitForTimeout(900)
      await dump(page, p(`14-menu-${i}-${text}`))
      await page.keyboard.press('Escape')
      await page.waitForTimeout(400)
      if (!(await tryClick(page, [/^More options$/i]))) break
    }
    await page.keyboard.press('Escape')
  }

  // Long-press / tap a user bubble for its actions.
  const bubble = page.getByText(/Outline the key milestones/).first()
  if (await bubble.count()) {
    await bubble.click().catch(() => undefined)
    await page.waitForTimeout(700)
    await dump(page, p('15-bubble-tap'))
  }

  if (await tryClick(page, [/right sidebar/i, /toggle panel/i, /panel/i, /overview/i, /files/i])) {
    await dump(page, p('20-right-panel'))
    await labels(page, p('20-right-panel'))
    await page.keyboard.press('Escape')
    await page.waitForTimeout(500)
  }

  // Full pages: what the rail opens.
  for (const [route, name] of [
    ['#/capabilities', '30-capabilities'],
    ['#/agents', '31-agents'],
    ['#/settings', '32-settings'],
    ['#/artifacts', '33-artifacts'],
    ['#/cron', '34-cron'],
    ['#/inbox', '35-inbox']
  ]) {
    await page.evaluate(hash => {
      window.location.hash = hash
    }, route)
    await page.waitForTimeout(2500)
    await dump(page, p(name))
    await labels(page, p(name))
  }
  await page.evaluate(() => {
    window.location.hash = '#/kanban'
  })
  await page.waitForTimeout(2000)
  const nav = page.locator('[data-slot="portal-workspace-page-nav-toggle"]').filter({ visible: true }).first()
  if (await nav.count()) {
    await nav.click().catch(() => undefined)
    await page.waitForTimeout(1000)
    await dump(page, p('36-nav-sheet'))
    await labels(page, p('36-nav-sheet'))
  }
}

/** The compact sessions sheet, from the leading Menu. */
async function openSheet(page: Page, name: string): Promise<void> {
  const toggle = page
    .locator('[data-slot="portal-compact-nav-toggle"], [data-slot="portal-chats-toggle"], [data-slot="portal-simple-chats-toggle"]')
    .filter({ visible: true })
    .first()
  if (!(await toggle.count())) return
  await toggle.click().catch(() => undefined)
  await page.waitForTimeout(1200)
  await dump(page, name)
  await labels(page, name)
  await page.mouse.click(404, 200).catch(() => undefined)
  await page.waitForTimeout(800)
}

test('the Webapp on a phone, for the Hermes Mobile reference', async () => {
  test.setTimeout(600_000)

  await withWebapp('mobile-reference', async (sandbox, provider, browser) => {
    seedUiPreferences(sandbox.hermesHome, {
      'hermes.desktop.agentShell.v1': 'true',
      'hermes.desktop.guidance.v1': JSON.stringify(GUIDANCE_SEEN),
      'hermes.desktop.interfaceMode.v1': 'advanced'
    })
    const chatUrl = { value: '' }
    for (const [index, scheme] of (['light', 'dark'] as const).entries()) {
      const page = await openPhone(browser, sandbox, scheme)
      try {
        await journey(page, provider, scheme, index === 0, chatUrl)
      } catch (error) {
        await dump(page, `${scheme}-99-failed`).catch(() => undefined)
        fs.writeFileSync(path.join(OUT, `${scheme}-99-error.txt`), String(error))
      }
      await page.context().close()
    }
  })
})
