import { useEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { t as tr } from '../i18n.ts';
import { localStoragePinStorage } from '../nodeSetup';
import { playPeer, readVolume, saveVolume, volumeKey } from '../peerVolume';
import Icon from './Icon';

export function VolumeMenu({ panel }: { panel: (el: HTMLDivElement | null) => void }) {
  return <details className="peer-volume">
    <summary aria-label={tr('peerVolume')} title={tr('peerVolume')}><Icon name="volume-2" size={20} /></summary>
    <div className="peer-volume-panel"><strong>{tr('peerVolume')}</strong><div ref={panel} /></div>
  </details>;
}

interface Props {
  panel: HTMLDivElement | null;
  user: string;
  name: string;
  serverUrl?: string;
  stream?: MediaStream | null;
  sinkId?: string | null;
  native?: boolean;
  sessionId?: number | null;
  peer?: number;
}

/** Controls can unmount on minimize without interrupting playback. */
export function RemoteAudio({ panel, user, name, serverUrl, stream, sinkId, native, sessionId, peer }: Props) {
  const key = serverUrl ? volumeKey(serverUrl, user) : '';
  const [volume, setVolume] = useState(() => key ? readVolume(localStoragePinStorage(), key) : 100);
  const [limited, setLimited] = useState(false);
  const audio = useRef<HTMLAudioElement>(null);
  const player = useRef<ReturnType<typeof playPeer> | null>(null);
  // The mesh adds tracks to an initially empty MediaStream in place. Programmatic
  // addTrack() does not fire an addtrack event, but the RTC snapshot rerenders.
  const track = stream?.getAudioTracks().find(t => t.readyState === 'live');
  useEffect(() => {
    setLimited(false);
    if (native || !audio.current || !stream || !track) return;
    const active = playPeer(audio.current, stream, sinkId ?? '', () => setLimited(true));
    player.current = active;
    return () => { active.close(); player.current = null; };
  }, [stream, track, sinkId, native]);
  useEffect(() => {
    if (!native) player.current?.set(volume);
    else if (sessionId) {
      void import('../bridge').then(({ invoke }) => invoke('native_call_set_volume', {
        sessionId, peer: peer ?? null, percent: volume,
      })).catch(() => undefined);
    }
  }, [volume, stream, track, sinkId, native, sessionId, peer]);

  function change(percent: number) {
    setVolume(percent);
    if (key) saveVolume(localStoragePinStorage(), key, percent);
  }
  const max = limited ? 100 : 200;
  const current = Math.min(max, volume);
  return <>
    {!native && <audio ref={audio} autoPlay playsInline />}
    {panel && createPortal(<div className="peer-volume-row">
      <label>{name}
        <input type="range" min={0} max={max} value={current} aria-valuetext={`${current}%`}
          onChange={event => change(event.currentTarget.valueAsNumber)} />
      </label>
      <output>{current}%</output>
      <button type="button" title={tr('peerVolumeReset')} aria-label={`${tr('peerVolumeReset')}: ${name}`}
        onClick={() => change(100)}>100%</button>
    </div>, panel)}
  </>;
}
