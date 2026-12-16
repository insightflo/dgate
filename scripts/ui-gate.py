#!/usr/bin/env python3
"""dgate UI Gate — automated Chromium design, contrast, layout, a11y, and config verification.

Spins up an isolated ephemeral `dgate serve` instance (temp DB, temp decision-api.json,
temp secrets.env — never touches real user state), drives real headless Chromium via
Playwright, and verifies KLIC tokens, light/dark mode, header Decision Gate switch,
settings dialog accessibility, API key write-only security, and zero layout overlap.

Usage:
  python3 scripts/ui-gate.py [--bin ./target/release/dgate] [--screenshots /tmp/ui-gate]
"""

from __future__ import annotations

import argparse
import json
import os
import re
import socket
import stat
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

from playwright.sync_api import sync_playwright

ROOT = Path(__file__).resolve().parent.parent


def find_free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def resolve_binary(explicit: str | None) -> Path:
    candidates = (
        [Path(explicit)]
        if explicit
        else [
            ROOT / "target" / "release" / "dgate",
            ROOT / "target" / "debug" / "dgate",
            ROOT / "target" / "release" / "dg",
            ROOT / "target" / "debug" / "dg",
        ]
    )
    for c in candidates:
        if c.is_file() and os.access(c, os.X_OK):
            return c
    raise SystemExit(
        "ui-gate: no built dgate/dg binary found — run `cargo build --release -p dgate-cli` first"
    )


def find_chromium_executable() -> str | None:
    """Locate an installed Chromium/Chrome binary if Playwright's default cache version differs."""
    cache_roots = [
        Path.home() / "Library" / "Caches" / "ms-playwright",
        Path.home() / ".cache" / "ms-playwright",
    ]
    for root in cache_roots:
        if not root.is_dir():
            continue
        for pattern in [
            "chromium_headless_shell-*/chrome-headless-shell-*/chrome-headless-shell",
            "chromium-*/chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
            "chromium-*/chrome-mac/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
            "chromium-*/chrome-linux/chrome",
        ]:
            matches = sorted(root.glob(pattern), reverse=True)
            for m in matches:
                if m.is_file() and os.access(m, os.X_OK):
                    return str(m)
    for sys_chrome in [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/usr/bin/chromium",
        "/usr/bin/google-chrome",
    ]:
        if Path(sys_chrome).is_file() and os.access(sys_chrome, os.X_OK):
            return sys_chrome
    return None


def launch_browser(pw):
    try:
        return pw.chromium.launch(headless=True)
    except Exception:
        exe = find_chromium_executable()
        if not exe:
            raise
        return pw.chromium.launch(headless=True, executable_path=exe)


def wait_for_server(base_url: str, timeout_s: float = 15.0) -> None:
    deadline = time.time() + timeout_s
    last_err = None
    while time.time() < deadline:
        try:
            with urllib.request.urlopen(f"{base_url}/api/decision-api/config", timeout=1.0) as r:
                if r.status == 200:
                    return
        except Exception as exc:  # noqa: BLE001
            last_err = exc
        time.sleep(0.15)
    raise RuntimeError(f"dgate serve did not become ready at {base_url}: {last_err}")


def parse_rgb(css_color: str) -> tuple[int, int, int]:
    m = re.search(r"rgba?\(\s*(\d+),\s*(\d+),\s*(\d+)", css_color)
    if not m:
        raise ValueError(f"unparseable color: {css_color!r}")
    return int(m.group(1)), int(m.group(2)), int(m.group(3))


def rel_luminance(rgb: tuple[int, int, int]) -> float:
    def ch(v: int) -> float:
        s = v / 255.0
        return s / 12.92 if s <= 0.03928 else ((s + 0.055) / 1.055) ** 2.4

    r, g, b = rgb
    return 0.2126 * ch(r) + 0.7152 * ch(g) + 0.0722 * ch(b)


def contrast_ratio(c1: tuple[int, int, int], c2: tuple[int, int, int]) -> float:
    l1, l2 = sorted((rel_luminance(c1), rel_luminance(c2)), reverse=True)
    return (l1 + 0.05) / (l2 + 0.05)


class GateRunner:
    def __init__(self) -> None:
        self.passed: list[str] = []
        self.failed: list[str] = []

    def check(self, name: str, condition: bool, detail: str = "") -> None:
        if condition:
            self.passed.append(name)
            print(f"  PASS  {name}" + (f" ({detail})" if detail else ""))
        else:
            self.failed.append(f"{name}: {detail}")
            print(f"  FAIL  {name}" + (f" — {detail}" if detail else ""))


def run_gate(bin_path: Path, screenshot_dir: Path | None) -> int:
    port = find_free_port()
    base_url = f"http://127.0.0.1:{port}"
    gate = GateRunner()

    with tempfile.TemporaryDirectory(prefix="dgate-ui-gate-") as tmp:
        tmp_path = Path(tmp)
        db_path = tmp_path / "decision.db"
        cfg_path = tmp_path / "decision-api.json"
        secrets_path = tmp_path / "secrets.env"
        wake_path = tmp_path / "lead-wake.json"

        env = os.environ.copy()
        for k in [
            "DECISION_API",
            "GEMINI_DECISION_API_KEY",
            "TYPESAFE_API_KEY",
            "JEV_API_KEY",
            "DECISION_API_MODEL",
            "DECISION_API_BASE_URL",
            "DECISION_API_FALLBACK_MODEL",
            "DECISION_API_FALLBACK_BASE_URL",
            "DECISION_API_FALLBACK_DISABLED",
            "DECISION_API_FALLBACK",
        ]:
            env.pop(k, None)
        env["DGATE_DB_PATH"] = str(db_path)
        env["DGATE_DECISION_API_CONFIG"] = str(cfg_path)
        env["DGATE_SECRETS_FILE"] = str(secrets_path)
        env["DGATE_WAKE_STATE_FILE"] = str(wake_path)

        proc = subprocess.Popen(
            [str(bin_path), "serve", "--port", str(port), "--db", str(db_path)],
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        try:
            wait_for_server(base_url)
            if screenshot_dir:
                screenshot_dir.mkdir(parents=True, exist_ok=True)

            page_errors: list[str] = []
            console_errors: list[str] = []
            failed_api: list[str] = []

            with sync_playwright() as pw:
                browser = launch_browser(pw)
                context = browser.new_context(viewport={"width": 1440, "height": 900})
                page = context.new_page()
                page.on("pageerror", lambda err: page_errors.append(str(err)))
                page.on(
                    "console",
                    lambda msg: console_errors.append(msg.text)
                    if msg.type == "error"
                    else None,
                )
                page.on(
                    "response",
                    lambda resp: failed_api.append(f"{resp.status} {resp.url}")
                    if "/api/" in resp.url and resp.status >= 400
                    else None,
                )

                page.goto(base_url, wait_until="domcontentloaded")
                page.wait_for_selector("#dgGateSwitch", state="visible", timeout=10000)
                page.wait_for_timeout(400)

                # 1. KLIC tokens & reduced-motion rules
                tokens = page.evaluate(
                    """() => {
                      const cs = getComputedStyle(document.documentElement);
                      const keys = ['--klic-surface','--klic-panel','--klic-accent','--klic-text','--klic-border','--klic-motion-fast'];
                      const out = {};
                      for (const k of keys) out[k] = cs.getPropertyValue(k).trim();
                      const hasReduced = [...document.styleSheets].some(ss => {
                        try { return [...ss.cssRules].some(r => r.cssText && r.cssText.includes('prefers-reduced-motion')); }
                        catch { return false; }
                      });
                      const thumbTransition = getComputedStyle(document.querySelector('.klic-switch-thumb')).transitionProperty;
                      return { out, hasReduced, thumbTransition };
                    }"""
                )
                gate.check(
                    "klic-tokens-defined",
                    all(bool(v) for v in tokens["out"].values()),
                    json.dumps(tokens["out"]),
                )
                gate.check(
                    "motion-reduced-and-compositor",
                    tokens["hasReduced"] and "transform" in tokens["thumbTransition"],
                    f"reduced={tokens['hasReduced']}, thumb={tokens['thumbTransition']}",
                )

                # 2. Dark mode contrast & screenshot
                dark_colors = page.evaluate(
                    """() => {
                      const b = getComputedStyle(document.body);
                      return { theme: document.documentElement.dataset.theme, bg: b.backgroundColor, fg: b.color };
                    }"""
                )
                dark_bg = parse_rgb(dark_colors["bg"])
                dark_fg = parse_rgb(dark_colors["fg"])
                dark_cr = contrast_ratio(dark_bg, dark_fg)
                gate.check(
                    "dark-theme-contrast",
                    dark_colors["theme"] == "dark" and rel_luminance(dark_bg) < 0.12 and dark_cr >= 7.0,
                    f"lum={rel_luminance(dark_bg):.3f}, contrast={dark_cr:.2f}:1",
                )
                if screenshot_dir:
                    page.screenshot(path=str(screenshot_dir / "dark-topology.png"))

                # 3. Header layout & zero overlap at 1440px and 1200px
                for vw in (1440, 1200):
                    page.set_viewport_size({"width": vw, "height": 900})
                    page.wait_for_timeout(150)
                    layout = page.evaluate(
                        """() => {
                          const hdr = document.querySelector('.topchrome').getBoundingClientRect();
                          const ids = ['#dgGateSwitch', '#todoToggle', '#pauseBtn', '#themeToggle', '#settingsBtn'];
                          const boxes = ids.map(sel => {
                            const el = document.querySelector(sel);
                            const r = el.getBoundingClientRect();
                            return { sel, x: r.x, y: r.y, w: r.width, h: r.height, right: r.right, bottom: r.bottom };
                          });
                          let overlaps = [];
                          for (let i = 0; i < boxes.length; i++) {
                            for (let j = i + 1; j < boxes.length; j++) {
                              const a = boxes[i], b = boxes[j];
                              const ox = Math.min(a.right, b.right) - Math.max(a.x, b.x);
                              const oy = Math.min(a.bottom, b.bottom) - Math.max(a.y, b.y);
                              if (ox > 1 && oy > 1) overlaps.push(`${a.sel}x${b.sel}`);
                            }
                          }
                          const overflow = document.documentElement.scrollWidth > document.documentElement.clientWidth + 1;
                          const inHeader = boxes.every(b => b.w >= 28 && b.h >= 30 && b.h <= 34 && b.right <= hdr.right + 1 && b.y >= hdr.y - 1);
                          const visibleThemeIcons = [...document.querySelectorAll('#themeToggle svg')].filter(s => getComputedStyle(s).display !== 'none').length;
                          return { overlaps, overflow, inHeader, visibleThemeIcons, boxes };
                        }"""
                    )
                    gate.check(
                        f"header-layout-{vw}px",
                        not layout["overlaps"]
                        and not layout["overflow"]
                        and layout["inHeader"]
                        and layout["visibleThemeIcons"] == 1,
                        f"overlaps={layout['overlaps']}, overflow={layout['overflow']}, inHeader={layout['inHeader']}, themeIcons={layout['visibleThemeIcons']}",
                    )
                page.set_viewport_size({"width": 1440, "height": 900})

                # 4. Right inspector clean separation (no inline form in Overview or Detail/Logs)
                # + Side panel visual block separation (recessed well vs elevated panel cards)
                overview_forms = page.locator("#inspContent [data-da-root]").count()
                sep_dark = page.evaluate(
                    """() => {
                      const insp = getComputedStyle(document.querySelector('.inspector'));
                      const blk = getComputedStyle(document.querySelector('.insp-block'));
                      const todo = getComputedStyle(document.querySelector('.todo-pane'));
                      const toolbar = getComputedStyle(document.querySelector('.todo-toolbar'));
                      const blkCount = document.querySelectorAll('#inspContent .insp-block').length;
                      return {
                        inspBg: insp.backgroundColor, blkBg: blk.backgroundColor,
                        blkBorderW: parseFloat(blk.borderTopWidth) || 0,
                        blkRadius: parseFloat(blk.borderTopLeftRadius) || 0,
                        todoBg: todo.backgroundColor, toolbarBg: toolbar.backgroundColor,
                        blkCount
                      };
                    }"""
                )
                gate.check(
                    "side-panel-block-separation-dark",
                    sep_dark["inspBg"] != sep_dark["blkBg"]
                    and sep_dark["todoBg"] != sep_dark["toolbarBg"]
                    and sep_dark["blkBorderW"] >= 1.0
                    and sep_dark["blkRadius"] >= 8.0
                    and sep_dark["blkCount"] >= 4,
                    f"well={sep_dark['inspBg']} vs card={sep_dark['blkBg']}, blocks={sep_dark['blkCount']}",
                )
                page.click("#node-decision")
                page.wait_for_timeout(150)
                detail_forms = page.locator("#inspContent [data-da-root]").count()
                detail_readonly = page.locator("#inspContent .insp-block [data-open-settings]").count()
                gate.check(
                    "inspector-free-of-settings-form",
                    overview_forms == 0 and detail_forms == 0 and detail_readonly == 1,
                    f"overview_forms={overview_forms}, detail_forms={detail_forms}, readonly_shortcut={detail_readonly}",
                )

                # 5. Light mode toggle + contrast + block separation + persistence + view independence
                page.click("#themeToggle")
                page.wait_for_timeout(150)
                light_colors = page.evaluate(
                    """() => {
                      const b = getComputedStyle(document.body);
                      const insp = getComputedStyle(document.querySelector('.inspector'));
                      const blk = getComputedStyle(document.querySelector('.insp-block'));
                      const todo = getComputedStyle(document.querySelector('.todo-pane'));
                      const toolbar = getComputedStyle(document.querySelector('.todo-toolbar'));
                      const chip = document.querySelector('.lc-quick .q-chip');
                      const chipCs = chip ? getComputedStyle(chip) : null;
                      const visibleThemeIcons = [...document.querySelectorAll('#themeToggle svg')].filter(s => getComputedStyle(s).display !== 'none').length;
                      return {
                        theme: document.documentElement.dataset.theme,
                        bg: b.backgroundColor, fg: b.color,
                        inspBg: insp.backgroundColor, blkBg: blk.backgroundColor,
                        todoBg: todo.backgroundColor, toolbarBg: toolbar.backgroundColor,
                        chipBg: chipCs ? chipCs.backgroundColor : null,
                        chipFg: chipCs ? chipCs.color : null,
                        visibleThemeIcons
                      };
                    }"""
                )
                light_bg = parse_rgb(light_colors["bg"])
                light_fg = parse_rgb(light_colors["fg"])
                light_cr = contrast_ratio(light_bg, light_fg)
                gate.check(
                    "light-theme-contrast",
                    light_colors["theme"] == "light"
                    and rel_luminance(light_bg) > 0.90
                    and light_cr >= 7.0
                    and light_colors["visibleThemeIcons"] == 1,
                    f"lum={rel_luminance(light_bg):.3f}, contrast={light_cr:.2f}:1, themeIcons={light_colors['visibleThemeIcons']}",
                )
                if light_colors["chipBg"] and light_colors["chipFg"]:
                    chip_cr = contrast_ratio(parse_rgb(light_colors["chipBg"]), parse_rgb(light_colors["chipFg"]))
                    gate.check(
                        "light-lead-console-chip-contrast",
                        chip_cr >= 4.5,
                        f"q-chip contrast={chip_cr:.2f}:1",
                    )

                # DOM-wide Light Mode surface & text contrast audit (catches any dark slab / unreadable text!)
                light_audit = page.evaluate(
                    """() => {
                      function parseRgba(s) {
                        const m = /rgba?\\(\\s*(\\d+),\\s*(\\d+),\\s*(\\d+)(?:,\\s*([\\d.]+))?/.exec(s || '');
                        if (!m) return null;
                        return { r: +m[1], g: +m[2], b: +m[3], a: m[4] === undefined ? 1 : +m[4] };
                      }
                      function blend(fg, bg) {
                        const a = fg.a;
                        return {
                          r: Math.round(fg.r * a + bg.r * (1 - a)),
                          g: Math.round(fg.g * a + bg.g * (1 - a)),
                          b: Math.round(fg.b * a + bg.b * (1 - a)),
                          a: 1
                        };
                      }
                      function lum(c) {
                        const ch = v => { const s = v / 255; return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4); };
                        return 0.2126 * ch(c.r) + 0.7152 * ch(c.g) + 0.0722 * ch(c.b);
                      }
                      function cr(c1, c2) {
                        const l1 = Math.max(lum(c1), lum(c2)), l2 = Math.min(lum(c1), lum(c2));
                        return (l1 + 0.05) / (l2 + 0.05);
                      }
                      function effectiveBg(el) {
                        const chain = [];
                        let cur = el;
                        while (cur && cur.nodeType === 1) {
                          const c = parseRgba(getComputedStyle(cur).backgroundColor);
                          if (c && c.a > 0) chain.push(c);
                          cur = cur.parentElement;
                        }
                        let acc = { r: 251, g: 252, b: 254, a: 1 };
                        for (let i = chain.length - 1; i >= 0; i--) acc = blend(chain[i], acc);
                        return acc;
                      }
                      const darkSlabs = [];
                      const lowContrast = [];
                      const targets = [
                        '.workers-box', '.workers-box-label', '.workers-count', '.empty-state',
                        '.card', '.role-pill', '.count-pill', '.addr-pill', '.pid-badge',
                        '.probe-box', '.probe-item', '.gate-copy', '.ready-pill',
                        '.insp-block', '.task-repo', '.dg-readonly-bar'
                      ];
                      for (const sel of targets) {
                        for (const el of document.querySelectorAll(sel)) {
                          const rect = el.getBoundingClientRect();
                          if (rect.width < 4 || rect.height < 4) continue;
                          const cs = getComputedStyle(el);
                          if (cs.visibility === 'hidden' || cs.display === 'none') continue;
                          const bg = effectiveBg(el);
                          const fg = parseRgba(cs.color);
                          if (rect.width >= 100 && rect.height >= 40 && lum(bg) < 0.35) {
                            darkSlabs.push(`${sel}(lum=${lum(bg).toFixed(2)}, bg=rgb(${bg.r},${bg.g},${bg.b}))`);
                          }
                          const directText = [...el.childNodes].some(n => n.nodeType === 3 && n.textContent.trim().length > 0);
                          if (directText && fg) {
                            const ratio = cr(fg, bg);
                            if (ratio < 4.0) {
                              lowContrast.push(`${sel}(cr=${ratio.toFixed(2)}:1, text=${el.textContent.trim().slice(0, 24)})`);
                            }
                          }
                        }
                      }
                      return { darkSlabs, lowContrast };
                    }"""
                )
                gate.check(
                    "light-mode-no-dark-slabs-or-low-contrast",
                    not light_audit["darkSlabs"] and not light_audit["lowContrast"],
                    f"darkSlabs={light_audit['darkSlabs']}, lowContrast={light_audit['lowContrast']}",
                )
                gate.check(
                    "side-panel-block-separation-light",
                    light_colors["inspBg"] != light_colors["blkBg"]
                    and light_colors["todoBg"] != light_colors["toolbarBg"],
                    f"well={light_colors['inspBg']} vs card={light_colors['blkBg']}",
                )
                if screenshot_dir:
                    page.screenshot(path=str(screenshot_dir / "light-topology.png"))

                # Reload keeps light theme; switching Factory view preserves theme
                page.reload(wait_until="domcontentloaded")
                page.wait_for_selector("#dgGateSwitch", state="visible", timeout=10000)
                page.wait_for_timeout(300)
                persisted_theme = page.evaluate("document.documentElement.dataset.theme")
                page.click('[data-view="factory"]')
                page.wait_for_timeout(150)
                factory_light_theme = page.evaluate("document.documentElement.dataset.theme")
                page.click('[data-view="topology"]')
                page.wait_for_timeout(150)
                gate.check(
                    "light-theme-persists-across-reload-and-views",
                    persisted_theme == "light" and factory_light_theme == "light",
                    f"after_reload={persisted_theme}, factory={factory_light_theme}",
                )

                # 6. Header Decision Gate ON/OFF switch roundtrip
                page.click("#dgGateSwitch")
                page.wait_for_timeout(300)
                checked_on = page.get_attribute("#dgGateSwitch", "aria-checked")
                disk_on = json.loads(cfg_path.read_text("utf-8")) if cfg_path.exists() else {}
                page.click("#dgGateSwitch")
                page.wait_for_timeout(300)
                checked_off = page.get_attribute("#dgGateSwitch", "aria-checked")
                disk_off = json.loads(cfg_path.read_text("utf-8")) if cfg_path.exists() else {}
                gate.check(
                    "header-decision-gate-switch-roundtrip",
                    checked_on == "true"
                    and disk_on.get("mode") == "on"
                    and checked_off == "false"
                    and disk_off.get("mode") == "off",
                    f"on=({checked_on},{disk_on.get('mode')}), off=({checked_off},{disk_off.get('mode')})",
                )

                # 7. Settings modal accessibility + Escape focus restore
                page.click("#settingsBtn")
                page.wait_for_timeout(200)
                dlg_a11y = page.evaluate(
                    """() => {
                      const dlg = document.getElementById('settingsDialog');
                      const open = Boolean(dlg && dlg.open);
                      const focusInside = Boolean(dlg && dlg.contains(document.activeElement));
                      const inputs = [...dlg.querySelectorAll('input')];
                      const allLabeled = inputs.every(i => i.labels && i.labels.length > 0);
                      return { open, focusInside, inputCount: inputs.length, allLabeled };
                    }"""
                )
                if screenshot_dir:
                    page.screenshot(path=str(screenshot_dir / "light-settings.png"))
                page.keyboard.press("Escape")
                page.wait_for_timeout(150)
                closed_focus = page.evaluate(
                    """() => ({
                      open: document.getElementById('settingsDialog').open,
                      activeId: document.activeElement ? document.activeElement.id : ''
                    })"""
                )
                gate.check(
                    "settings-dialog-a11y-and-escape-focus",
                    dlg_a11y["open"]
                    and dlg_a11y["focusInside"]
                    and dlg_a11y["allLabeled"]
                    and not closed_focus["open"]
                    and closed_focus["activeId"] == "settingsBtn",
                    f"open={dlg_a11y}, afterEsc={closed_focus}",
                )

                # 8. Settings modal full save + API key 0600 write-only security
                test_primary_key = "UIGATE-GEMINI-KEY-0123456789"
                test_fallback_key = "UIGATE-JEV-KEY-9876543210"
                page.click("#settingsBtn")
                page.wait_for_timeout(150)
                page.click('[data-st-mode="shadow"]')
                page.fill("#stModel", "gemini-decision-2")
                page.fill("#stFbModel", "jev-latest")
                page.fill("#stTimeout", "2500")
                page.fill("#stPrimaryKey", test_primary_key)
                page.fill("#stFallbackKey", test_fallback_key)
                page.click("#stSaveBtn")
                page.wait_for_timeout(400)

                if screenshot_dir:
                    page.click('[data-theme-pick="dark"]')
                    page.wait_for_timeout(150)
                    page.screenshot(path=str(screenshot_dir / "dark-settings.png"))

                with urllib.request.urlopen(f"{base_url}/api/decision-api/config", timeout=2.0) as r:
                    api_text = r.read().decode("utf-8")
                api_json = json.loads(api_text)["decision_api"]
                dom_html = page.evaluate("document.documentElement.innerHTML")
                pk_val = page.input_value("#stPrimaryKey")
                fk_val = page.input_value("#stFallbackKey")
                sec_mode = stat.S_IMODE(os.stat(secrets_path).st_mode) if secrets_path.exists() else 0
                cfg_text = cfg_path.read_text("utf-8") if cfg_path.exists() else ""

                gate.check(
                    "settings-save-and-key-security",
                    api_json["mode"] == "shadow"
                    and api_json["effective_mode"] == "shadow"
                    and api_json["timeout_ms"] == 2500
                    and api_json["keys"]["primary_available"] is True
                    and api_json["keys"]["fallback_available"] is True
                    and sec_mode == 0o600
                    and test_primary_key not in api_text
                    and test_fallback_key not in api_text
                    and test_primary_key not in cfg_text
                    and test_fallback_key not in cfg_text
                    and test_primary_key not in dom_html
                    and test_fallback_key not in dom_html
                    and pk_val == ""
                    and fk_val == "",
                    f"mode={api_json['mode']}, eff={api_json['effective_mode']}, secrets_chmod={oct(sec_mode)}",
                )

                # 9. Zero runtime console / page / API errors
                gate.check(
                    "zero-runtime-errors",
                    not page_errors and not console_errors and not failed_api,
                    f"page={len(page_errors)}, console={len(console_errors)}, api={len(failed_api)}",
                )

                browser.close()
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()

    print(f"\nui-gate summary: {len(gate.passed)} passed, {len(gate.failed)} failed")
    if gate.failed:
        for f in gate.failed:
            print(f"  - {f}", file=sys.stderr)
        return 1
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="dgate headless Chromium UI design gate")
    parser.add_argument("--bin", help="Path to dgate/dg binary")
    parser.add_argument("--screenshots", help="Optional directory to save verification PNGs")
    args = parser.parse_args()
    bin_path = resolve_binary(args.bin)
    shot_dir = Path(args.screenshots) if args.screenshots else None
    print(f"Running dgate ui-gate against {bin_path} ...")
    return run_gate(bin_path, shot_dir)


if __name__ == "__main__":
    raise SystemExit(main())
