import { createRoot } from "react-dom/client";
import { RatchetPanel, useRatchet } from "../src/components/RatchetPanel";
import "../src/styles.css";

function Fixture({ chat }: { chat: string }) {
  const c = useRatchet(chat, true);
  return (
    <>
      <button onClick={() => c.show(true)}>v3</button>
      {c.open && <RatchetPanel controls={c} />}
    </>
  );
}
export function mount(chat: string) {
  createRoot(document.body.appendChild(document.createElement("main"))).render(<Fixture chat={chat} />);
}
