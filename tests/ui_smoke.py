"""Exercise rendered UI with mocked Tauri IPC against an existing dev server."""

import argparse
import json
from pathlib import Path

from playwright.sync_api import expect, sync_playwright


MOCK_TAURI = r"""
(() => {
  localStorage.setItem('i18nextLng', 'en');
  const saved = JSON.parse(localStorage.getItem('smokeSettings') || 'null') || {
    networkMode: 'global', workspacePath: 'workspace',
    autoOpenWorkspace: false, installTimeout: 600,
  };
  const dashboard = () => ({
    root: 'D:\\PortableAI', workspace: 'D:\\PortableAI\\workspace', ...saved,
    tools: [{
      id: 'smoke-cli', name: 'Smoke CLI', kind: 'ai-cli', required: false,
      status: 'missing', wantedVersion: 'latest', installSource: 'npm',
      basePath: 'D:\\PortableAI\\tools\\smoke-cli', hostAvailable: false,
    }],
    health: { summary: 'healthy', checks: [{
      id: 'workspace', label: 'Workspace', status: 'ok', message: 'Writable',
    }] },
  });
  const pending = new Map();
  window.__smoke = { calls: [], cancellationRequested: false, finishCancellation: null };
  window.__TAURI_INTERNALS__ = {
    invoke: async (command, args = {}) => {
      window.__smoke.calls.push({ command, args });
      switch (command) {
        case 'bootstrap':
        case 'dashboard': return dashboard();
        case 'marketplace_tools': return [{
          id: 'market-smoke', name: 'Market Smoke CLI', description: 'Local test fixture',
          packageName: 'market-smoke', category: 'AI Tool', homepage: 'https://example.com',
          inManifest: true, installed: false,
        }];
        case 'save_settings':
          Object.assign(saved, args);
          localStorage.setItem('smokeSettings', JSON.stringify(saved));
          return null;
        case 'install_tool':
        case 'install_marketplace_tool':
          if (typeof args.operationId !== 'string' || !args.operationId) {
            throw new Error('Installation requires an operation ID');
          }
          return new Promise((resolve, reject) => {
            pending.set(args.operationId, { resolve, reject });
          });
        case 'cancel_operation': {
          const operation = pending.get(args.operationId);
          if (!operation) throw new Error('Cancellation operation ID does not match install');
          window.__smoke.cancellationRequested = true;
          window.__smoke.finishCancellation = () => {
            pending.delete(args.operationId);
            operation.reject('Operation cancelled');
          };
          return true;
        }
        default: throw new Error(`Unexpected IPC command: ${command}`);
      }
    },
  };
})();
"""


def check_viewport(page, output, width, height):
    page.set_viewport_size({"width": width, "height": height})
    page.screenshot(path=str(output / f"dashboard-{width}x{height}.png"))
    assert page.evaluate(
        """() => [...document.querySelectorAll('button, input, .glass-panel')]
            .filter(element => element.getClientRects().length)
            .every(element => {
              const bounds = element.getBoundingClientRect();
              return bounds.left >= 0 && bounds.right <= innerWidth;
            })"""
    ), f"Visible content overflows horizontally at {width}x{height}"
    for button in page.locator(".actions button").all():
        expect(button).to_be_visible()
        button.scroll_into_view_if_needed()
        bounds = button.bounding_box()
        assert bounds and bounds["y"] >= 0 and bounds["y"] + bounds["height"] <= height
    page.locator(".log-panel").scroll_into_view_if_needed()
    expect(page.locator(".log-panel")).to_be_in_viewport()
    page.screenshot(path=str(output / f"actions-log-{width}x{height}.png"))
    page.evaluate("window.scrollTo(0, 0)")


def open_settings(page):
    page.get_by_role("button", name="Settings", exact=True).first.click()
    dialog = page.get_by_role("dialog", name="Settings", exact=True)
    expect(dialog).to_be_visible()
    return dialog


def run_smoke(url, output):
    output.mkdir(parents=True, exist_ok=True)
    errors = []
    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(channel="msedge", headless=True)
        try:
            page = browser.new_page(viewport={"width": 1180, "height": 760})
            page.on("pageerror", lambda error: errors.append(str(error)))
            page.on("console", lambda message: errors.append(f"{message.text} {message.location}")
                    if message.type == "error" else None)
            page.add_init_script(MOCK_TAURI)
            page.goto(url, wait_until="networkidle")
            expect(page.get_by_role("button", name="Install", exact=True)).to_be_visible()

            for width, height in [(1180, 760), (980, 640)]:
                check_viewport(page, output, width, height)
                dialog = open_settings(page)
                page.screenshot(path=str(output / f"settings-{width}x{height}.png"))
                save = dialog.get_by_role("button", name="Save", exact=True)
                save.scroll_into_view_if_needed()
                expect(save).to_be_in_viewport()
                page.screenshot(path=str(output / f"settings-actions-{width}x{height}.png"))
                dialog.get_by_role("button", name="Close", exact=True).click()

            dialog = open_settings(page)
            dialog.get_by_role("spinbutton").fill("1200")
            dialog.get_by_role("button", name="Save", exact=True).click()
            expect(dialog).not_to_be_visible()
            page.reload(wait_until="networkidle")
            dialog = open_settings(page)
            expect(dialog.get_by_role("spinbutton")).to_have_value("1200")
            dialog.get_by_role("spinbutton").fill("1800")
            dialog.get_by_role("button", name="Close", exact=True).click()
            dialog = open_settings(page)
            expect(dialog.get_by_role("spinbutton")).to_have_value("1200")
            dialog.get_by_role("button", name="Close", exact=True).click()

            page.get_by_role("button", name="Install", exact=True).click()
            page.get_by_role("button", name="Cancel install", exact=True).click()
            page.wait_for_function("window.__smoke.cancellationRequested")
            assert page.evaluate(
                "window.__smoke.calls.find(c => c.command === 'install_tool').args.timeoutSecs"
            ) == 1200, "Installation must use the saved timeout"
            expect(page.locator(".actions > button.primary")).to_be_disabled()
            page.screenshot(path=str(output / "cancelling.png"))
            page.evaluate("window.__smoke.finishCancellation()")
            expect(page.get_by_role("button", name="Install", exact=True)).to_be_enabled()
            expect(page.get_by_role("button", name="Cancel install", exact=True)).not_to_be_visible()

            page.get_by_role("button", name="Tool Market", exact=True).click()
            market = page.get_by_role("dialog", name="Tool Market", exact=True)
            market.get_by_role("button", name="Install", exact=True).click()
            cancel = market.get_by_role("button", name="Cancel install", exact=True)
            expect(cancel).to_be_in_viewport()
            page.screenshot(path=str(output / "marketplace-installing-980x640.png"))
            card = market.locator(".marketplace-card").bounding_box()
            for button in market.locator(".marketplace-card-buttons button").all():
                bounds = button.bounding_box()
                assert bounds and card and bounds["x"] >= card["x"]
                assert bounds["x"] + bounds["width"] <= card["x"] + card["width"]
            page.evaluate("window.__smoke.cancellationRequested = false")
            cancel.click()
            page.wait_for_function("window.__smoke.cancellationRequested")
            page.evaluate("window.__smoke.finishCancellation()")
            expect(market.get_by_role("button", name="Install", exact=True)).to_be_enabled()
            assert not errors, f"Browser errors: {errors}"
            print(json.dumps({"result": "passed", "viewports": ["1180x760", "980x640"],
                              "checks": ["settings save/reload", "discard edits", "cancel IPC",
                                         "busy until cancellation completes", "saved install timeout",
                                         "no console errors", "no horizontal overflow",
                                         "actions and logs reachable by scrolling",
                                         "marketplace cancellation and button layout"],
                              "screenshots": str(output)}))
        finally:
            browser.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--url", default="http://127.0.0.1:1421")
    parser.add_argument("--output", type=Path, default=Path("logs/quality"))
    args = parser.parse_args()
    run_smoke(args.url, args.output)
