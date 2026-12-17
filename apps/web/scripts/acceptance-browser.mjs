import assert from 'node:assert/strict'
import { chromium, webkit } from 'playwright-core'

// Test the installed Windows browsers. Keep the pinned WebKit on Unix.
const channel = process.env.IA2_WINDOWS_BROWSER ?? (process.platform === 'win32' ? 'msedge' : undefined)
if (channel) assert.ok(['msedge', 'chrome'].includes(channel))
export const browserName = channel ?? 'WebKit'
export const browserPath = channel ? undefined : webkit.executablePath()

export async function launchBrowser() {
  const browser = channel ? await chromium.launch({ channel }) : await webkit.launch()
  console.log('Browser', browserName, browser.version())
  return browser
}

// These checks also run on Windows engineering PCs with Node 20.
export function deferred() {
  let resolve, reject
  const promise = new Promise((done, fail) => { resolve = done; reject = fail })
  return { promise, resolve, reject }
}
