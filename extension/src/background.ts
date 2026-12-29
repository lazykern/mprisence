/**
 * Background script (service worker for Chromium, persistent script for Firefox).
 *
 * Responsibilities:
 *   - Connect to native messaging host (mprisence web host mode)
 *   - Forward content script updates to the bridge
 *   - Forward bridge commands to the correct content script
 *   - Handle heartbeat / connection lifecycle
 */

import type { BridgeMessage, ExtMessage } from "./types";
import { NativeMessagingPort } from "./utils/native-messaging";

// Injected by esbuild define at build time
declare var __GIT_SHA__: string | undefined;
import { detectBrowser, makeSourceId } from "./utils/browser-detect";
import { PROTOCOL_VERSION } from "./types";

// ─── Native messaging port ───────────────────────────────────────

const nativePort = new NativeMessagingPort();
const browser = detectBrowser();

// ─── Tab state tracking ──────────────────────────────────────────

/**
 * Map of tab ID → whether the tab has media playing.
 * Used to filter commands to the correct tab.
 */
const activeTabs = new Map<number, string>();

// ─── Native host message handling ─────────────────────────────────

function onBridgeMessage(msg: BridgeMessage): void {
  switch (msg.type) {
    case "hello":
      console.log(
        `[mprisence] Bridge connected: v${msg.bridge_version}, protocol ${msg.protocol}`
      );

      // Protocol version check
      if (msg.protocol !== PROTOCOL_VERSION) {
        console.warn(
          `[mprisence] Protocol MISMATCH: extension=${PROTOCOL_VERSION}, bridge=${msg.protocol}`
        );
      }
      if (msg.git_sha) {
        console.log(`[mprisence] Bridge git SHA: ${msg.git_sha}`);
      }
      break;

    case "command":
      console.log(
        `[mprisence] ← Command from bridge: ${msg.command} source=${msg.source_id}`
      );
      forwardCommandToTab(msg);
      break;

    case "heartbeat":
      // Bridge sends heartbeat to check liveness
      // No response needed - just receiving keeps the connection alive
      break;
  }
}

function onBridgeDisconnect(): void {
  console.log("[mprisence] Bridge disconnected");
}

/**
 * Forward an MPRIS command to the content script in the correct tab.
 *
 * Content scripts cannot know their own tab ID at runtime, so source_id
 * contains tabId=0 as a placeholder. Instead of parsing it, reverse-lookup
 * the real tab ID from activeTabs (keyed by real tab ID, valued by source_id).
 */
function forwardCommandToTab(msg: BridgeMessage & { type: "command" }): void {
  // Reverse-lookup: find tab whose source_id matches command target
  for (const [tabId, sourceId] of activeTabs) {
    if (sourceId === msg.source_id) {
      sendCommandToTab(tabId, msg.command, msg.position_ms);
      return;
    }
  }

  // Fallback: parse tab ID from source_id (Chromium may have real tab ID)
  const parts = msg.source_id.split(":");
  const tabId = parseInt(parts[2] ?? "", 10);
  if (!isNaN(tabId) && tabId > 0) {
    sendCommandToTab(tabId, msg.command, msg.position_ms);
    return;
  }

  // Last resort: broadcast to all active tabs
  console.debug(`[mprisence] No tab match for source_id="${msg.source_id}", broadcasting`);
  for (const [tid] of activeTabs) {
    sendCommandToTab(tid, msg.command, msg.position_ms);
  }
}

function sendCommandToTab(
  tabId: number,
  command: string,
  positionMs?: number
): void {
  chrome.tabs.sendMessage(
    tabId,
    {
      type: "command",
      command,
      position_ms: positionMs,
    },
    (response) => {
      const err = chrome.runtime.lastError;
      if (err) {
        console.debug(`[mprisence] Command to tab ${tabId} failed:`, err.message);
      }
    }
  );
}

// ─── Content script message handling ──────────────────────────────

function sourceIdForSender(
  originalSourceId: string,
  sender: chrome.runtime.MessageSender
): string {
  const tabId = sender.tab?.id;
  if (tabId === undefined) return originalSourceId;

  const frameId = sender.frameId ?? 0;
  return `${makeSourceId(browser, tabId, frameId)}:frame`;
}

function sendRemoveForTab(tabId: number, reason: string): void {
  const sourceId = activeTabs.get(tabId);
  if (!sourceId) return;

  console.log(`[mprisence] ← Remove from tab ${tabId}: source=${sourceId} (${reason})`);
  activeTabs.delete(tabId);
  chrome.action?.setBadgeText({ tabId, text: "" });
  nativePort.send({
    type: "remove",
    source_id: sourceId,
  });
}

function onContentMessage(
  msg: ExtMessage,
  sender: chrome.runtime.MessageSender
): void {
  if (!msg || !msg.type) return;

  // Track active tabs
  if (msg.type === "update") {
    const tabId = sender.tab?.id;
    const bridgeMsg: ExtMessage = {
      ...msg,
      source_id: sourceIdForSender(msg.source_id, sender),
    };
    console.log(
      `[mprisence] ← Update from tab ${tabId}: source=${bridgeMsg.source_id} site=${bridgeMsg.site} "${bridgeMsg.metadata.title ?? "?"}" status=${bridgeMsg.playback.status} pos=${bridgeMsg.playback.position_ms} dur=${bridgeMsg.playback.duration_ms}`
    );
    if (tabId !== undefined) {
      activeTabs.set(tabId, bridgeMsg.source_id);
    }

    // Update badge
    setBadge(bridgeMsg.site, tabId);

    // Forward to native host
    nativePort.send(bridgeMsg);
  }

  if (msg.type === "remove") {
    const tabId = sender.tab?.id;
    const bridgeMsg: ExtMessage = {
      ...msg,
      source_id: sourceIdForSender(msg.source_id, sender),
    };
    console.log(`[mprisence] ← Remove from tab ${tabId}: source=${bridgeMsg.source_id}`);
    if (tabId !== undefined) {
      activeTabs.delete(tabId);
      chrome.action?.setBadgeText({ tabId, text: "" });
    }

    nativePort.send(bridgeMsg);
  }
}

// ─── Badge ────────────────────────────────────────────────────────

const BADGE_COLORS: Record<string, [number, number, number]> = {
  youtube_music: [255, 0, 0],   // red
  generic: [100, 100, 100],     // gray
};

function setBadge(site: string, tabId?: number): void {
  const text = site === "youtube_music" ? "YTM" : site === "generic" ? "MED" : site.slice(0, 4).toUpperCase();
  const color = BADGE_COLORS[site] ?? [0, 150, 0];
  if (tabId !== undefined) {
    chrome.action?.setBadgeText({ tabId, text });
    chrome.action?.setBadgeBackgroundColor({ tabId, color: `rgb(${color[0]},${color[1]},${color[2]})` });
  } else {
    chrome.action?.setBadgeText({ text });
    chrome.action?.setBadgeBackgroundColor({ color: `rgb(${color[0]},${color[1]},${color[2]})` });
  }
}

function clearBadge(): void {
  chrome.action?.setBadgeText({ text: "" });
}

self.addEventListener("unload", () => {
  nativePort.disconnect();
});

// ─── Generic fallback: dynamic content-script registration ─────────
//
// The generic collector runs on unsupported sites only when the user opts
// in (options page sets `genericEnabled` + grants the <all_urls> optional
// permission). We register content.js + page-world.js on <all_urls> minus
// the statically-matched supported sites, so exactly one instance runs per
// page. Registration IS the enable-gate: the scripts need no storage checks.

const GENERIC_CONTENT_ID = "mprisence-generic-content";
const GENERIC_PAGEWORLD_ID = "mprisence-generic-pageworld";

function supportedMatches(): string[] {
  return chrome.runtime.getManifest().content_scripts?.[0]?.matches ?? [];
}

function matchPatternToRegex(pattern: string): RegExp {
  const escaped = pattern.replace(/[.+?^${}()|[\]\\]/g, "\\$&").replace(/\*/g, ".*");
  return new RegExp(`^${escaped}$`);
}

function isSupportedTabUrl(url: string | undefined): boolean {
  if (!url) return true;
  if (!url.startsWith("http://") && !url.startsWith("https://")) return true;
  return supportedMatches().some((p) => matchPatternToRegex(p).test(url));
}

async function injectIntoOpenTabs(): Promise<boolean> {
  if (!chrome.scripting?.executeScript || !chrome.tabs?.query) return false;
  const hasPerm = await chrome.permissions
    .contains({ origins: ["<all_urls>"] })
    .catch(() => false);
  if (!hasPerm) return false;

  try {
    const tabs = await chrome.tabs.query({ url: ["http://*/*", "https://*/*"] });
    let attempted = 0;
    let succeeded = 0;
    for (const tab of tabs) {
      if (tab.id === undefined || isSupportedTabUrl(tab.url)) continue;
      attempted += 1;
      let tabOk = true;
      try {
        await chrome.scripting.executeScript({
          target: { tabId: tab.id },
          files: ["content.js"],
        });
      } catch {
        tabOk = false;
      }
      try {
        await chrome.scripting.executeScript({
          target: { tabId: tab.id },
          files: ["page-world.js"],
          world: "MAIN",
        });
      } catch {
        tabOk = false;
      }
      if (tabOk) succeeded += 1;
    }
    return attempted === 0 || succeeded > 0;
  } catch (e: any) {
    console.warn("[mprisence] open-tab injection failed:", e?.message ?? e);
    return false;
  }
}

let genericSyncChain: Promise<boolean> = Promise.resolve(false);

function syncGenericRegistration(): Promise<boolean> {
  const run = genericSyncChain.then(
    () => syncGenericRegistrationOnce(),
    () => syncGenericRegistrationOnce()
  );
  genericSyncChain = run;
  return run;
}

async function syncGenericRegistrationOnce(): Promise<boolean> {
  if (!chrome.scripting?.registerContentScripts) return false; // unsupported browser
  const enabled =
    (await chrome.storage.local.get("genericEnabled")).genericEnabled === true;
  const hasPerm = await chrome.permissions
    .contains({ origins: ["<all_urls>"] })
    .catch(() => false);
  const shouldRun = enabled && hasPerm;

  const existing = await chrome.scripting
    .getRegisteredContentScripts({ ids: [GENERIC_CONTENT_ID, GENERIC_PAGEWORLD_ID] })
    .catch(() => [] as chrome.scripting.RegisteredContentScript[]);

  try {
    if (shouldRun && existing.length === 0) {
      const exclude = supportedMatches();
      await chrome.scripting.registerContentScripts([
        {
          id: GENERIC_CONTENT_ID,
          matches: ["<all_urls>"],
          excludeMatches: exclude,
          js: ["content.js"],
          runAt: "document_idle",
        },
        {
          id: GENERIC_PAGEWORLD_ID,
          matches: ["<all_urls>"],
          excludeMatches: exclude,
          js: ["page-world.js"],
          runAt: "document_idle",
          world: "MAIN",
        },
      ]);
      console.log("[mprisence] generic fallback registered");
    } else if (!shouldRun && existing.length > 0) {
      await chrome.scripting.unregisterContentScripts({
        ids: existing.map((s) => s.id),
      });
      console.log("[mprisence] generic fallback unregistered");
    }
    if (shouldRun) {
      return await injectIntoOpenTabs();
    }
    return false;
  } catch (e: any) {
    console.warn("[mprisence] generic registration sync failed:", e?.message ?? e);
    return false;
  }
}

chrome.storage?.onChanged?.addListener((changes, area) => {
  if (area === "local" && "genericEnabled" in changes) {
    void syncGenericRegistration();
  }
});

// Own the enable-state from the permission itself, not from the popup's
// continuation. A Firefox popup closes when the permission doorhanger appears,
// killing any code after `await permissions.request` - so the popup can never
// reliably persist the flag. These events fire regardless, and also let the
// user enable/disable straight from the browser's permission UI.
function hasAllUrls(p?: chrome.permissions.Permissions): boolean {
  return (p?.origins ?? []).includes("<all_urls>");
}

chrome.permissions?.onAdded?.addListener((p) => {
  if (hasAllUrls(p)) void chrome.storage.local.set({ genericEnabled: true });
});

chrome.permissions?.onRemoved?.addListener((p) => {
  if (hasAllUrls(p)) void chrome.storage.local.set({ genericEnabled: false });
});

// Toolbar click opens the options page. The generic toggle needs an
// <all_urls> permission grant, and the doorhanger for it is only reliably
// clickable from a full tab - inside a toolbar popup the prompt renders behind
// the popup and can't be reached.
chrome.action?.onClicked?.addListener(() => {
  chrome.runtime.openOptionsPage();
});

// ─── Init ─────────────────────────────────────────────────────────

async function init(): Promise<void> {
  // SHA-256 of built files. Same approach as zenctl's computeFingerprint().
  let extFingerprint: string | undefined;
  try {
    const FILES = ["background.js", "content.js", "page-world.js", "manifest.json"];
    const enc = new TextEncoder();
    const parts: Uint8Array[] = [];
    for (const rel of FILES) {
      parts.push(enc.encode(rel));
      parts.push(new Uint8Array([0]));
      const text = await fetch(chrome.runtime.getURL(rel)).then((r) => r.text());
      parts.push(enc.encode(text));
      parts.push(new Uint8Array([0]));
    }
    const total = parts.reduce((s, p) => s + p.length, 0);
    const merged = new Uint8Array(total);
    let off = 0;
    for (const p of parts) merged.set(p, off), (off += p.length);
    const hash = await crypto.subtle.digest("SHA-256", merged);
    extFingerprint = Array.from(new Uint8Array(hash))
      .map((b) => b.toString(16).padStart(2, "0"))
      .join("");
    console.log(`[mprisence] extension fingerprint ${extFingerprint.slice(0, 12)}…`);
  } catch (e) {
    console.warn("[mprisence] fingerprint failed:", e?.message ?? e);
  }

  nativePort.connect(onBridgeMessage, onBridgeDisconnect);

  nativePort.send({
    type: "hello",
    browser,
    extension_version: chrome.runtime.getManifest().version,
    protocol: PROTOCOL_VERSION,
    git_sha: (typeof __GIT_SHA__ !== "undefined" ? __GIT_SHA__ : undefined) as string | undefined,
    extension_fingerprint: extFingerprint,
  });

  chrome.runtime.onMessage.addListener(
    (msg: any, sender: chrome.runtime.MessageSender, sendResponse: (res?: any) => void) => {
      if (msg?.type === "inject-generic") {
        syncGenericRegistration().then((injected) => sendResponse({ injected }));
        return true;
      }
      onContentMessage(msg, sender);
      return false;
    }
  );

  chrome.tabs?.onRemoved?.addListener((tabId) => {
    sendRemoveForTab(tabId, "tab closed");
  });

  // Re-assert generic registration on every startup (registrations persist
  // across restarts, but the granted permission may have been revoked).
  void syncGenericRegistration();
}

init();
