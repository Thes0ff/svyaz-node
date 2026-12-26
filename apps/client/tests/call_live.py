"""Run from the repo root after cargo build -p messeger-server and dev:web on 5198."""
import os
import shutil
import subprocess
import tempfile
from contextlib import contextmanager
from pathlib import Path
from uuid import uuid4
from playwright.sync_api import sync_playwright

BASE = 'http://127.0.0.1:5198'
NODE = 'http://127.0.0.1:5199'


@contextmanager
def server():
    exe = Path(os.environ['CARGO_TARGET_DIR']) / 'debug' / ('svyaz-server.exe' if os.name == 'nt' else 'svyaz-server')
    with tempfile.TemporaryDirectory() as profile:
        env = dict(os.environ, SVYAZ_UPNP_ENABLED='0', SVYAZ_REGISTRATION_MODE='open',
                   SVYAZ_E2EE_RATCHET='1', SFU_BIND_ADDR='127.0.0.1:0', SFU_PUBLIC_IP='127.0.0.1', TURN_ENABLED='0')
        binary = shutil.copy(exe, profile)
        process = subprocess.Popen([binary, '--data-dir', profile, '--bind-host', '127.0.0.1', '--port', '5199'],
                                   env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            yield process
        finally:
            process.terminate()
            process.wait(5)


def route(r):
    response = r.fetch(url=r.request.url.replace(BASE, NODE), timeout=8000)
    if response.status >= 400:
        print('HTTP', response.status)
    r.fulfill(response=response)


def matrix(page, text):
    for width in (360, 1280):
        page.set_viewport_size({'width': width, 'height': 720})
        for theme in ('light', 'dark'):
            page.evaluate('t=>document.documentElement.dataset.theme=t', theme)
            label = page.get_by_text(text, exact=False).first
            assert label.is_visible() and label.evaluate('e=>e.getBoundingClientRect().right<=innerWidth && e.scrollWidth<=e.clientWidth')


def wait(page, condition):
    page.wait_for_function(f'()=>ctl.error || ({condition})', timeout=20000)
    assert not page.evaluate('ctl.error'), ascii(page.evaluate('ctl.error'))


with server() as process, sync_playwright() as pw:
    browser = pw.chromium.launch(args=['--use-fake-device-for-media-stream', '--use-fake-ui-for-media-stream', '--autoplay-policy=no-user-gesture-required'])
    print('Chromium', browser.version, flush=True)
    assert process.poll() is None
    pages = [browser.new_page(), browser.new_page()]
    a, b = pages
    for p in pages:
        p.route('**/api/**', route)
        p.goto(BASE + '/src/web/engine.ts')
        p.on('pageerror', lambda e: print(e.name, flush=True))
        p.evaluate('''async ([name,node])=>{
          const ws=window.WebSocket;
          const PC=window.RTCPeerConnection;
          window.RTCPeerConnection=class extends PC {constructor(...args){super(...args);window.pc=this}};
          const WorkerImpl=window.Worker;
          window.Worker=class extends WorkerImpl {constructor(url,opts){super(url,opts);if(opts?.name==='svyaz-frame-1')window.mediaWorker=this}};
          window.WebSocket=class extends ws {constructor(url,protocols){super(String(url).replace(location.host,new URL(node).host),protocols)}};
          const {webEngine}=await import('/src/bridge.ts');window.e=await webEngine();
          window.connect=e.startWs.bind(e);e.startWs=()=>{};
          const info=await e.api.get('/api/node/info');await e.selectNode(location.origin,info.public_key);
          window.me=await e.register(name,crypto.randomUUID(),null,null,1);
          window.act=(action,value)=>e.ratchetAction(action,window.chat??'',value);
          await act('unlock','isolated-browser-test');
        }''', ['test'+uuid4().hex[:10], NODE])
    group = a.evaluate('async id=>(await e.createGroupChat("Test",null,[id])).id', b.evaluate('me.id'))
    b.evaluate('async()=>{const [i]=await e.listGroupInvites();if(i)await e.acceptGroupInvite(i.id)}')
    for p in pages:
        p.evaluate('async id=>{window.chat=id;await e.syncAll();const v=await act("preview");await act("approve",v.challenge)}', group)
    for p in pages:
        p.evaluate('''async()=>{
          await e.syncAll();connect();document.body.replaceChildren();
          const {default:refresh}=await import('/@react-refresh');refresh.injectIntoGlobalHook(window);
          window.$RefreshReg$=()=>{};window.$RefreshSig$=()=>x=>x;window.__vite_plugin_react_preamble_installed__=true;
          const {mount}=await import('/tests/callFixture.tsx'); mount(me.id);
        }''')
        p.wait_for_function('window.ctl && e.wsOnline')
    b.evaluate('window.saved=window.RTCRtpScriptTransform; window.RTCRtpScriptTransform=undefined')
    b.evaluate('ctl.join(chat)')
    b.wait_for_function('!!ctl.error')
    matrix(b, 'Защищённый звонок недоступен')
    b.evaluate('window.RTCRtpScriptTransform=window.saved;render(true)')
    b.wait_for_function('!!document.querySelector("[role=status]")')
    matrix(b, 'сервер имеет доступ')
    b.evaluate('render(false)')
    # Hold the joining device's first ACK with the real PC already sending
    # into the transform. No RTP payload may be published before release.
    b.evaluate('''()=>{
      const post=e.api.post.bind(e.api);
      e.api.post=async(path,body,...rest)=>{
        if(path.endsWith('/crypto-call') && body.phase===2 && !window.released){
          await new Promise(resolve=>window.releaseAck=()=>{window.released=true;resolve()});
        }
        return post(path,body,...rest);
      };
    }''')
    for p in pages:
        p.evaluate('ctl.join(chat)')
        if p is b:
            wait(b, 'window.releaseAck && pc.connectionState==="connected"')
            b.wait_for_function('async()=>[...(await pc.getStats()).values()].some(s=>s.type==="media-source" && s.kind==="audio" && s.totalSamplesDuration>0.25)', timeout=3500)
            assert b.evaluate('async()=>[...(await pc.getStats()).values()].filter(s=>s.type==="outbound-rtp").every(s=>!s.bytesSent)')
            b.evaluate('releaseAck()')
            print('ACK barrier: live microphone, zero RTP payload bytes OK')
        wait(p, 'ctl.security.startsWith("Сквозное") && ctl.state==="active"')
        assert p.evaluate('''async()=>e.api.post(`/api/calls/${chat}/guest-links`, {ttl_minutes:10})
                             .then(()=>false,err=>err.status===403)''')
    for p in pages:
        wait(p, 'ctl.participants.length===2 && ctl.security.endsWith("2") && Object.keys(ctl.streams).length===1')
        p.wait_for_function('async()=>ctl.error || [...(await pc.getStats()).values()].some(s=>s.type==="inbound-rtp" && s.kind==="audio" && s.totalAudioEnergy>0 && s.packetsReceived>20)', timeout=10000)
        assert not p.evaluate('ctl.error'), ascii(p.evaluate('ctl.error'))
        matrix(p, 'Сквозное шифрование')
    print('Two-way audio and UI matrix OK', flush=True)
    a.evaluate('ctl.toggleCamera()')
    b.wait_for_function('Array.from(document.querySelectorAll("video")).some(v=>v.videoWidth>0)',timeout=15000)
    print('VP8 decoded after rekey OK', flush=True)
    a.evaluate('ctl.leave()')
    wait(b, 'ctl.participants.length===1 && ctl.security.endsWith("1")')
    a.evaluate('ctl.join(chat)')
    for p in pages:
        wait(p, 'ctl.state==="active" && ctl.participants.length===2 && ctl.security.endsWith("2")')
    a.evaluate('async id=>{await e.kickMember(chat,id)}', b.evaluate('me.id'))
    wait(a, 'ctl.participants.length===1 && ctl.security.endsWith("1")')
    b.wait_for_function('ctl.state==="idle"')
    assert b.evaluate('''async()=>e.api.post(`/api/chats/${chat}/crypto-call`, {hash:""})
                         .then(()=>false,err=>err.status===404)''')
    a.evaluate('mediaWorker.terminate()')
    a.wait_for_function('ctl.state==="idle" && pc.connectionState==="closed"',timeout=9000)
    matrix(a, 'Медиа приостановлено')
    print('Silent Worker termination closed the protected PC OK')
    print('Leave, rejoin, eviction rekey and revoked mailbox access OK')
    # A separate, explicitly accepted legacy instance is required for guests.
    legacy = a.evaluate('async id=>(await e.createGroupChat("Guest",null,[id])).id', b.evaluate('me.id'))
    a.once('dialog', lambda dialog: dialog.accept())
    a.evaluate('id=>ctl.join(id)', legacy)
    wait(a, 'ctl.state==="active"')
    matrix(a, 'сервер имеет доступ')
    token = a.evaluate('async id=>(await e.api.post(`/api/calls/${id}/guest-links`, {ttl_minutes:10})).token', legacy)
    guest = browser.new_page()
    guest.route('**/api/**', route)
    guest.goto(BASE + '/join/' + token)
    guest.get_by_label('Имя для звонка').wait_for(timeout=7000)
    matrix(guest, 'Сервер имеет доступ')
    guest.evaluate('''async()=>{
      window.join = () => fetch(`/api/guest/calls/${location.pathname.split('/').pop()}/join`,
        {method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({display_name:'guest'})});
      window.session = await (await join()).json();
      window.ice = () => fetch(`/api/guest/rooms/${session.room_id}/ice`, {headers:{Authorization:`Bearer ${session.token}`}});
    }''')
    assert guest.evaluate('async()=>(await ice()).ok')
    a.evaluate('ctl.leave()')
    a.wait_for_function('async id=>!(await e.groupCallInfo(id)).active', arg=legacy)
    a.once('dialog', lambda dialog: dialog.accept())
    a.evaluate('id=>ctl.join(id)', legacy)
    wait(a, 'ctl.state==="active"')
    assert guest.evaluate('async()=>!(await join()).ok && (await ice()).status===403')
    print('Guest warning, protected room link denial and stale JWT/link rejection OK')
    browser.close()
