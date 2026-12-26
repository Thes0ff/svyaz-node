"""Requires an isolated open-registration test node with v3 enabled on :5199."""
from playwright.sync_api import sync_playwright
from uuid import uuid4
import os

base='http://127.0.0.1:5198'
node=os.environ.get('SVYAZ_MIXED_TEST_NODE','http://127.0.0.1:5199')
assert node.startswith('http://127.0.0.1:')
with sync_playwright() as pw:
    browser=pw.chromium.launch()
    pages=[]
    mixed='SVYAZ_MIXED_TEST_NODE' in os.environ
    names=['browserpeer'] if mixed else ['test'+uuid4().hex[:10] for _ in range(2)]
    for name in names:
        page=browser.new_page()
        pages.append(page)
        def route(r):
            res=r.fetch(url=r.request.url.replace(base,node),timeout=8000)
            if res.status>=400: print(r.request.url.split('?')[0],res.status)
            r.fulfill(response=res)
        page.route('**/api/**',route)
        page.goto(base+'/src/web/engine.ts')
        page.on('pageerror',lambda err: print(err.name,flush=True))
        page.evaluate('''async name=>{
          const {webEngine}=await import('/src/bridge.ts');window.e=await webEngine();
          window.connect=e.startWs.bind(e);
          e.startWs=()=>{}; // Explicit sync first, then test the isolated WS upstream.
          const info=await e.api.get('/api/node/info');
          await e.selectNode(location.origin,info.public_key);
          window.me=await e.register(name,crypto.randomUUID(),null,null,1);
          window.act=(action,value)=>e.ratchetAction(action,window.chat??'',value);
          await act('unlock','isolated-browser-test');
        }''',name)
    if mixed:
        print('ready',flush=True)
        chat=input()
        page.evaluate('async id=>{window.chat=id;await e.syncAll();const v=await act("preview");await act("approve",v.challenge)}',chat)
        page.evaluate('act("send","from browser")')
        print('sent',flush=True)
        assert input()=='sent'
        assert page.evaluate('async()=>{await e.syncAll();return (await act("status")).rows.at(-1).body}')=='from native'
        print(page.evaluate('me.id'),flush=True)
        page.evaluate('async id=>{window.chat=id;await e.syncAll();const v=await act("preview");await act("approve",v.challenge)}',input())
        page.evaluate('act("send","browser group")')
        print('group',flush=True)
        assert input()=='sent'
        assert page.evaluate('async()=>{await e.syncAll();return (await act("status")).rows.at(-1).body}')=='native group'
        browser.close()
        raise SystemExit(0)
    a,b=pages
    chat=a.evaluate('async name=>(await e.createChat(name)).id',names[1])
    for p in pages:
        p.evaluate('async id=>{window.chat=id;await e.syncAll()}',chat)
        p.evaluate('async()=>{const v=await act("preview");await act("approve",v.challenge)}')
    for p in pages:
        assert p.evaluate('async()=>{await e.syncAll();return (await act("status")).status}')=='active'
        assert p.evaluate('e.sendText(chat,"forbidden").then(()=>false,()=>true)')
    for sender,receiver in [(a,b),(b,a)]:
        sender.evaluate('act("send","private test")')
        assert receiver.evaluate('async()=>{await e.syncAll();return (await act("status")).rows.at(-1).body}')=='private test'
    b.evaluate('act("lock")')
    assert b.evaluate('act("unlock","wrong-password").then(()=>false,()=>true)')
    assert b.evaluate('async()=>(await act("unlock","isolated-browser-test")).rows.length')==2
    print('Browser DM, downgrade, lock, restore OK')
    group=a.evaluate('async id=>(await e.createGroupChat("Test",null,[id])).id',b.evaluate('me.id'))
    b.evaluate('async()=>{const [i]=await e.listGroupInvites();if(i)await e.acceptGroupInvite(i.id)}')
    for p in pages:
        p.evaluate('async id=>{window.chat=id;await e.syncAll();const v=await act("preview");await act("approve",v.challenge)}',group)
    # Simulate losing the original distribution while retaining the Olm session.
    b.evaluate('''()=>{
      const get=e.api.get.bind(e.api);
      e.api.get=async path=>{
        const page=await get(path);
        if(path.includes(chat+'/crypto-events?'))page.events=page.events.filter(r=>r.class!=='room-key');
        return page;
      };
    }''')
    a.evaluate('act("send","group test")')
    assert b.evaluate('async()=>{await e.syncAll();await e.syncAll();return (await act("status")).status}')=='waiting'
    assert a.evaluate('''async()=>{
      const entries=await e.api.get(`/api/chats/${chat}/crypto-events?after_seq=0&limit=32`);
      return entries.events.filter(r=>r.class==='key-control').length;
    }''')==1
    a.evaluate('e.syncAll()')
    assert b.evaluate('async()=>{await e.syncAll();return (await act("status")).rows.at(-1).body}')=='group test'
    print('Browser Megolm automatic repair and deduplication OK')
    b.evaluate('act("lock")')
    b.evaluate('''async()=>{
      document.body.replaceChildren();
      const {default:refresh}=await import('/@react-refresh');
      refresh.injectIntoGlobalHook(window);
      window.$RefreshReg$=()=>{};window.$RefreshSig$=()=>x=>x;
      window.__vite_plugin_react_preamble_installed__=true;
      const {mount}=await import('/tests/ratchetFixture.tsx');mount(chat);
    }''')
    b.get_by_role('button',name='v3').click(timeout=5000)
    for width in (360,1280):
        b.set_viewport_size({'width':width,'height':720})
        for theme in ('light','dark'):
            b.evaluate('t=>document.documentElement.dataset.theme=t',theme)
            dialog=b.get_by_role('dialog')
            assert dialog.evaluate('d=>d.scrollWidth<=d.clientWidth && d.getBoundingClientRect().right<=innerWidth')
            assert dialog.get_by_placeholder('Не менее 8 символов').is_visible()
    b.get_by_placeholder('Не менее 8 символов').fill('isolated-browser-test')
    b.get_by_role('button',name='Разблокировать').click()
    b.wait_for_function("document.body.innerText.includes('E2EE v3 включено') || !!document.querySelector('[role=alert]')",timeout=7000)
    assert not b.get_by_role('alert').count(),ascii(b.get_by_role('alert').inner_text())
    print('Panel 360/1280 light/dark OK')
    b.evaluate('''node=>{
      const ws=window.WebSocket;
      window.WebSocket=class extends ws {
        constructor(url,protocols){super(String(url).replace(location.host,new URL(node).host),protocols)}
      };
      connect();
    }''',node)
    b.wait_for_function("e.wsOnline",timeout=7000)
    a.evaluate('act("send","awake")')
    b.wait_for_function('async ()=>(await act("status")).rows?.at(-1)?.body==="awake"',timeout=7000)
    b.evaluate('e.stopWs()')
    a.evaluate('act("send","asleep")')
    b.evaluate('connect()')
    b.wait_for_function('async ()=>(await act("status")).rows?.at(-1)?.body==="asleep"',timeout=7000)
    print('WS wake and reconnect OK')
    browser.close()
