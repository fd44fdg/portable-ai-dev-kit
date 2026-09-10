import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { setImmediate } from 'node:timers/promises';
import vm from 'node:vm';
import test from 'node:test';
import ts from 'typescript';

const source = readFileSync(new URL('../src/main.tsx', import.meta.url), 'utf8');
const compiled = ts.transpileModule(`${source}\nexports.testApp = App;`, {
  compilerOptions: { module: ts.ModuleKind.CommonJS, jsx: ts.JsxEmit.React, esModuleInterop: true },
}).outputText;
const tool = (id) => ({
  id, name: id, kind: 'runtime', required: true, status: 'missing',
  installSource: 'test', basePath: `D:/test/${id}`, hostAvailable: false,
});
const dashboard = {
  root: 'D:/test', workspace: 'D:/test/workspace', workspacePath: 'workspace',
  networkMode: 'global', autoOpenWorkspace: false, installTimeout: 600,
  tools: [tool('node'), tool('git')], health: { summary: 'healthy', checks: [] },
};
const success = { success: true, message: 'Installed', output: '' };

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((ok, fail) => { resolve = ok; reject = fail; });
  return { promise, resolve, reject };
}

// Execute production handlers through JSX controls. IPC and browser effects are simulated;
// this harness does not claim DOM rendering, focus behavior, or native-process coverage.
async function mount(invoke) {
  const hooks = [];
  const effects = [];
  const timers = new Map();
  let cursor = 0;
  let dirty = true;
  let timerId = 0;
  let tree;
  const sameDeps = (a, b) => a && b && a.length === b.length && a.every((v, i) => Object.is(v, b[i]));
  const memo = (factory, deps) => {
    const index = cursor++;
    if (!hooks[index] || !sameDeps(hooks[index].deps, deps)) hooks[index] = { value: factory(), deps };
    return hooks[index].value;
  };
  const react = {
    createElement: (type, props, ...children) => ({ type, props: { ...props, children } }),
    StrictMode: 'strict-mode',
    useState(initial) {
      const index = cursor++;
      if (!(index in hooks)) hooks[index] = typeof initial === 'function' ? initial() : initial;
      return [hooks[index], (next) => {
        const value = typeof next === 'function' ? next(hooks[index]) : next;
        if (!Object.is(value, hooks[index])) { hooks[index] = value; dirty = true; }
      }];
    },
    useRef: (initial) => memo(() => ({ current: initial }), []),
    useMemo: memo,
    useCallback: (callback, deps) => memo(() => callback, deps),
    useEffect(effect, deps) {
      const index = cursor++;
      if (!hooks[index] || !sameDeps(hooks[index].deps, deps)) {
        effects.push(() => {
          hooks[index]?.cleanup?.();
          hooks[index] = { deps, cleanup: effect() };
        });
      }
    },
  };
  const translation = { t: (key) => key, i18n: { language: 'en', changeLanguage() {} } };
  const schedule = (callback, kind) => { timers.set(++timerId, { callback, kind }); return timerId; };
  const context = vm.createContext({
    exports: {}, AbortController, console, crypto: globalThis.crypto,
    document: { getElementById: () => ({}) },
    window: {
      setTimeout: (callback) => schedule(callback, 'timeout'),
      clearTimeout: (id) => timers.delete(id),
      setInterval: (callback) => schedule(callback, 'interval'),
      clearInterval: (id) => timers.delete(id),
      addEventListener() {}, removeEventListener() {},
    },
    require(name) {
      if (name === 'react') return react;
      if (name === 'react-dom/client') return { createRoot: () => ({ render() {} }) };
      if (name === '@tauri-apps/api/core') return { invoke };
      if (name === 'react-i18next') return { useTranslation: () => translation };
      if (name === 'lucide-react') return new Proxy({}, { get: (_, icon) => String(icon) });
      if (name === './i18n' || name === './styles.css') return {};
      throw new Error(`Unexpected import: ${name}`);
    },
  });
  vm.runInContext(compiled, context, { filename: 'main.cjs' });
  const flush = async () => {
    for (let i = 0; i < 20; i++) {
      if (dirty) {
        cursor = 0;
        dirty = false;
        tree = context.exports.testApp();
        effects.splice(0).forEach((effect) => effect());
      }
      await setImmediate();
      if (!dirty && effects.length === 0) return;
    }
    throw new Error('App did not settle');
  };
  const nodes = (node = tree) => {
    if (Array.isArray(node)) return node.flatMap((child) => nodes(child));
    if (!node || typeof node !== 'object') return [];
    return [node, ...nodes(node.props?.children)];
  };
  const text = (node) => {
    if (Array.isArray(node)) return node.map(text).join('');
    if (node == null || typeof node === 'boolean') return '';
    return typeof node === 'object' ? text(node.props?.children) : String(node);
  };
  const find = (predicate) => {
    const result = nodes().find(predicate);
    assert.ok(result, 'Expected control to exist');
    return result;
  };
  const button = (label) => {
    const result = nodes().find((node) => node.type === 'button' &&
      (text(node).trim() === label || node.props['aria-label'] === label));
    assert.ok(result, `Expected button: ${label}`);
    return result;
  };
  await flush();
  const unmount = () => {
    for (const hook of hooks) hook?.cleanup?.();
  };
  return { flush, find, button, timers, unmount };
}

test('successful installation stays busy until completion and then allows another operation', async () => {
  const pending = deferred();
  const app = await mount((command) => command === 'install_tool' ? pending.promise : Promise.resolve(dashboard));
  app.button('actionInstall').props.onClick();
  await app.flush();
  assert.equal(app.button('actionInstalling').props.disabled, true);
  pending.resolve(success);
  await app.flush();
  assert.equal(app.button('actionInstall').props.disabled, false);
  assert.equal([...app.timers.values()].filter((timer) => timer.kind === 'interval').length, 0);
});

test('cancel requests native cancellation for the current installation', async () => {
  const pending = deferred();
  const calls = [];
  const app = await mount((command, args) => {
    calls.push({ command, args });
    return command === 'install_tool' ? pending.promise : Promise.resolve(dashboard);
  });
  app.button('actionInstall').props.onClick();
  await app.flush();
  app.button('cancelInstall').props.onClick();
  await app.flush();
  const installation = calls.find((call) => call.command === 'install_tool');
  const cancellation = calls.find((call) => call.command === 'cancel_operation');
  assert.ok(cancellation, 'Cancel must reach the native backend');
  assert.ok(installation.args.operationId, 'Installation must have an operation ID');
  assert.equal(cancellation.args.operationId, installation.args.operationId);
  assert.equal(app.button('actionInstalling').props.disabled, true, 'Stay busy until native operation ends');
  pending.resolve(success);
  await app.flush();
});

test('finishing an earlier dashboard refresh cannot unlock a later installation', async () => {
  const first = deferred();
  const second = deferred();
  const refresh = deferred();
  let bootstraps = 0;
  let installs = 0;
  const app = await mount((command) => {
    if (command === 'bootstrap') return ++bootstraps === 2 ? refresh.promise : Promise.resolve(dashboard);
    if (command === 'install_tool') return ++installs === 1 ? first.promise : second.promise;
    return Promise.resolve(success);
  });
  app.button('actionInstall').props.onClick();
  first.resolve(success);
  await app.flush();
  app.button('gitkindRuntime').props.onClick();
  await app.flush();
  const install = app.button('actionInstall');
  if (!install.props.disabled) install.props.onClick();
  await app.flush();
  refresh.resolve(dashboard);
  await app.flush();
  if (installs === 1) {
    app.button('actionInstall').props.onClick();
    await app.flush();
  }
  assert.equal(installs, 2, 'Second installation must become available after refresh');
  assert.equal(app.button('actionInstalling').props.disabled, true, 'Pending installation must remain busy');
  assert.ok([...app.timers.values()].some((timer) => timer.kind === 'interval'), 'Elapsed timer must remain active');
  second.resolve(success);
  await app.flush();
});

test('saving settings includes the edited installation timeout', async () => {
  const calls = [];
  const app = await mount((command, args) => {
    calls.push({ command, args });
    return Promise.resolve(dashboard);
  });
  await app.button('settingsTitle').props.onClick();
  await app.flush();
  app.find((node) => node.type === 'input' && node.props.type === 'number').props.onChange({ target: { value: '1200' } });
  await app.flush();
  await app.find((node) => node.type === 'form').props.onSubmit({ preventDefault() {} });
  assert.equal(calls.find((call) => call.command === 'save_settings').args.installTimeout, 1200);
});

test('closing settings discards a timeout edit before the next installation', async () => {
  let installation;
  const app = await mount((command, args) => {
    if (command === 'install_tool') installation = args;
    return Promise.resolve(command === 'bootstrap' ? dashboard : success);
  });
  await app.button('settingsTitle').props.onClick();
  await app.flush();
  app.find((node) => node.type === 'input' && node.props.type === 'number').props.onChange({ target: { value: '1200' } });
  await app.flush();
  app.button('close').props.onClick();
  await app.flush();
  await app.button('actionInstall').props.onClick();
  assert.equal(installation.timeoutSecs, dashboard.installTimeout);
});

test('reopened application uses the persisted timeout for installations and settings', async () => {
  let installation;
  const app = await mount((command, args) => {
    if (command === 'install_tool') installation = args;
    return Promise.resolve(command === 'bootstrap' ? { ...dashboard, installTimeout: 900 } : success);
  });
  await app.button('actionInstall').props.onClick();
  assert.equal(installation.timeoutSecs, 900);
  await app.flush();
  await app.button('settingsTitle').props.onClick();
  await app.flush();
  assert.equal(app.find((node) => node.type === 'input' && node.props.type === 'number').props.value, 900);
});

test('marketplace and main installations cannot overlap and marketplace cancellation reaches its operation', async () => {
  const pending = deferred();
  const calls = [];
  const marketTool = {
    id: 'example', name: 'Example', description: '', packageName: 'example',
    category: 'Tools', homepage: 'https://example.com', inManifest: false, installed: false,
  };
  const app = await mount((command, args) => {
    calls.push({ command, args });
    if (command === 'bootstrap') return Promise.resolve({ ...dashboard, installTimeout: 900 });
    if (command === 'marketplace_tools') return Promise.resolve([marketTool]);
    if (command === 'install_marketplace_tool') return pending.promise;
    return Promise.resolve(true);
  });
  const staleMainInstall = app.button('actionInstall').props.onClick;
  await app.button('toolMarket').props.onClick();
  await app.flush();
  app.button('install').props.onClick();
  await app.flush();
  assert.equal(app.button('actionInstall').props.disabled, true);
  await staleMainInstall();
  assert.equal(calls.filter((call) => call.command === 'install_tool').length, 0);
  assert.equal([...app.timers.values()].filter((timer) => timer.kind === 'interval').length, 1);
  await app.button('cancelInstall').props.onClick();
  await app.flush();
  const installation = calls.find((call) => call.command === 'install_marketplace_tool');
  assert.equal(installation.args.timeoutSecs, 900);
  assert.ok(installation.args.operationId);
  assert.equal(calls.find((call) => call.command === 'cancel_operation').args.operationId, installation.args.operationId);
  assert.equal(app.button('cancelling').props.disabled, true);
  pending.resolve(success);
  await app.flush();
  assert.equal(app.button('actionInstall').props.disabled, false);
});

test('a failed cancellation keeps installation busy and allows cancellation retry', async () => {
  const pending = deferred();
  const app = await mount((command) => {
    if (command === 'install_tool') return pending.promise;
    if (command === 'cancel_operation') return Promise.reject('Cancel transport failed');
    return Promise.resolve(dashboard);
  });
  app.button('actionInstall').props.onClick();
  await app.flush();
  await app.button('cancelInstall').props.onClick();
  await app.flush();
  assert.equal(app.button('actionInstalling').props.disabled, true);
  assert.equal(app.button('cancelInstall').props.disabled, false);
  pending.resolve(success);
  await app.flush();
});

test('unmount stops the elapsed timer while an installation is pending', async () => {
  const pending = deferred();
  const app = await mount((command) => command === 'install_tool' ? pending.promise : Promise.resolve(dashboard));
  app.button('actionInstall').props.onClick();
  await app.flush();
  assert.equal([...app.timers.values()].filter((timer) => timer.kind === 'interval').length, 1);
  app.unmount();
  assert.equal([...app.timers.values()].filter((timer) => timer.kind === 'interval').length, 0);
  pending.resolve(success);
  await app.flush();
});
