import { createRoot } from 'react-dom/client';
import { useGroupCall } from '../src/hooks/useGroupCall';
import GroupCallOverlay from '../src/components/GroupCallOverlay';
import { guestWarning } from '../src/callSecurity';
import '../src/styles.css';

function Fixture({ me, guest }: {me: string; guest: boolean}) {
  const c = useGroupCall(me);
  Object.assign(window, { ctl: c });
  if (!guest && c.state === 'idle') return <div role="alert">{c.error}</div>;
  return <GroupCallOverlay {...c} title="Группа" meId={me} joining={c.state === 'joining'}
    security={guest ? guestWarning : c.security} roomId={null} onToggleCamera={c.toggleCamera}
    onToggleMic={c.toggleMic} onToggleMinimize={c.toggleMinimize} onLeave={c.leave}/>;
}
export function mount(me: string) {
  const root = createRoot(document.body.appendChild(document.createElement('main')));
  const render = (guest = false) => root.render(<Fixture me={me} guest={guest} />);
  Object.assign(window, { render });
  render();
}
