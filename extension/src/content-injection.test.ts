import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import vm from "node:vm";

const __dirname = dirname(fileURLToPath(import.meta.url));
const extRoot = join(__dirname, "..");

function createStubbedContext(href: string) {
  const url = new URL(href);
  const windowListeners: Array<{ type: string; fn: unknown }> = [];
  const documentListeners: Array<{ type: string; fn: unknown }> = [];
  const runtimeMessageListeners: unknown[] = [];

  class FakeMutationObserver {
    observe() {}
    disconnect() {}
  }

  class FakeCustomEvent {
    type: string;
    detail: unknown;
    constructor(type: string, init?: { detail?: unknown }) {
      this.type = type;
      this.detail = init?.detail;
    }
  }

  const location = {
    href: url.href,
    origin: url.origin,
    hostname: url.hostname,
    pathname: url.pathname,
    search: url.search,
    hash: url.hash,
  };

  const doc = {
    title: "Test Show | Custom Radio",
    documentElement: {},
    body: {},
    querySelector: () => null,
    querySelectorAll: () => [],
    addEventListener(type: string, fn: unknown) {
      documentListeners.push({ type, fn });
    },
    removeEventListener() {},
  };

  const navigator = {
    userAgent: "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/159.0.0.0 Safari/537.36",
    mediaSession: { metadata: null, playbackState: "none" },
  };

  const chrome = {
    runtime: {
      onMessage: {
        addListener(fn: unknown) {
          runtimeMessageListeners.push(fn);
        },
      },
      sendMessage() {
        return Promise.resolve();
      },
      lastError: undefined,
    },
  };

  const win: Record<string, unknown> = {
    location,
    document: doc,
    navigator,
    chrome,
    CustomEvent: FakeCustomEvent,
    MutationObserver: FakeMutationObserver,
    URL,
    addEventListener(type: string, fn: unknown) {
      windowListeners.push({ type, fn });
    },
    removeEventListener() {},
    dispatchEvent() {
      return true;
    },
    setInterval() {
      return 1;
    },
    clearInterval() {},
    setTimeout() {
      return 1;
    },
    clearTimeout() {},
    console: {
      log() {},
      warn() {},
      error() {},
      debug() {},
    },
  };
  win.window = win;
  win.globalThis = win;
  win.self = win;

  const context = vm.createContext(win);
  return {
    context,
    windowListeners,
    documentListeners,
    runtimeMessageListeners,
  };
}

for (const browser of ["chromium", "firefox"]) {
  test(`${browser}: built content.js and page-world.js survive double injection without duplicate listeners`, () => {
    const contentJs = readFileSync(join(extRoot, "dist", browser, "content.js"), "utf8");
    const pageWorldJs = readFileSync(join(extRoot, "dist", browser, "page-world.js"), "utf8");
    const env = createStubbedContext("https://custom.radio.test/live");

    vm.runInContext(contentJs, env.context, { filename: `${browser}/content.js` });
    vm.runInContext(pageWorldJs, env.context, { filename: `${browser}/page-world.js` });

    const firstWinCount = env.windowListeners.length;
    const firstDocCount = env.documentListeners.length;
    const firstRuntimeCount = env.runtimeMessageListeners.length;

    assert.ok(firstWinCount > 0, "content.js should register window listeners on first run");
    assert.equal(firstRuntimeCount, 1, "content.js should register one runtime message listener");

    assert.doesNotThrow(() => {
      vm.runInContext(contentJs, env.context, { filename: `${browser}/content.js` });
    });
    assert.doesNotThrow(() => {
      vm.runInContext(pageWorldJs, env.context, { filename: `${browser}/page-world.js` });
    });

    assert.equal(env.windowListeners.length, firstWinCount);
    assert.equal(env.documentListeners.length, firstDocCount);
    assert.equal(env.runtimeMessageListeners.length, firstRuntimeCount);
  });
}
