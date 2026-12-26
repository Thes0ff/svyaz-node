"""Run against pnpm dev:web with Python Playwright, using an isolated context."""
import os
from playwright.sync_api import sync_playwright

base = os.environ.get('SVYAZ_TEST_WEB', 'http://127.0.0.1:5198')
with sync_playwright() as pw:
    browser = pw.chromium.launch()
    for fallback in (False, True):
        ctx = browser.new_context()
        if fallback:
            ctx.add_init_script("Object.defineProperty(navigator,'locks',{value:undefined})")
            ctx.add_init_script("Object.defineProperty(window,'BroadcastChannel',{value:undefined})")
        a, b = ctx.new_page(), ctx.new_page()
        for page in (a, b):
            page.goto(base + '/src/web/ratchetStore.ts')
            page.evaluate('''async () => {
              const { RatchetStore } = await import('/src/web/ratchetStore.ts');
              const wasm = await import('/src/web/wasm/messeger_crypto.js');
              await wasm.default();
              const root = JSON.parse(wasm.identity_root_generate());
              window.lost=false;
              window.v=new RatchetStore('browser-test',()=>window.lost=true);
              window.unlock=()=>v.unlock('test-local-only',{op:'init',root:root.secret_b64,
                address:{node_id:'test',identity_id:root.identity_id,device_id:'device',generation:1}});
              window.change=()=>v.commit({op:'check'},m=>{m.count=(m.count??0)+1});
            }''')
        assert a.evaluate('!!navigator.locks') != fallback
        a.evaluate('unlock()')
        a.evaluate('Promise.all([change(),change()])')
        assert b.evaluate('v.unlock("wrong-password",{}).then(()=>false,()=>true)')
        a.evaluate('v.assertOwner()')
        b.evaluate('unlock()')
        if not fallback:
            a.wait_for_function('window.lost', timeout=5000)
        assert a.evaluate('v.assertOwner().then(()=>false,()=>true)')
        assert a.evaluate('change().then(()=>false,()=>true)')
        assert b.evaluate('''async()=>{let n; await v.commit({op:'check'},m=>n=m.count);return n}''') == 2
        assert not b.evaluate('JSON.stringify(localStorage).includes("test-local-only")')
        print('CAS fallback' if fallback else 'Web Locks', 'OK')
        ctx.close()
    browser.close()
