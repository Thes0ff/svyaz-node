import { t as tr, subscribeLanguage } from "../i18n.ts";
// Fully offline emoji picker. A small curated set keeps the bundle light and
// works without any network fetch (the app must stay usable behind a relay).
import { useState } from "react";
import Icon, { type IconName } from "./Icon";

function makeGROUPS(): { id: string; label: string; icon: IconName; emojis: string[] }[] { return [
  {
    id: "smileys",
    label: tr("EmojiPicker457"),
    icon: "smile",
    emojis: [
      "😀", "😃", "😄", "😁", "😆", "😅", "🤣", "😂", "🙂", "🙃",
      "😉", "😊", "😇", "🥰", "😍", "🤩", "😘", "😗", "😚", "😙",
      "😋", "😛", "😜", "🤪", "😝", "🤑", "🤗", "🤭", "🤫", "🤔",
      "🤐", "🤨", "😐", "😑", "😶", "😏", "😒", "🙄", "😬", "🤥",
      "😌", "😔", "😪", "🤤", "😴", "😷", "🤒", "🤕", "🤢", "🤮",
      "🥵", "🥶", "🥴", "😵", "🤯", "🤠", "🥳", "😎", "🤓", "🧐",
      "😕", "😟", "🙁", "😮", "😯", "😲", "😳", "🥺", "😦", "😧",
      "😨", "😰", "😥", "😢", "😭", "😱", "😖", "😣", "😞", "😓",
      "😩", "😫", "🥱", "😤", "😡", "😠", "🤬", "😈", "👿", "💀",
    ],
  },
  {
    id: "gestures",
    label: tr("EmojiPicker458"),
    icon: "user",
    emojis: [
      "👍", "👎", "👌", "🤌", "🤏", "✌️", "🤞", "🤟", "🤘", "🤙",
      "👈", "👉", "👆", "👇", "☝️", "👋", "🤚", "🖐", "✋", "🖖",
      "👏", "🙌", "🤝", "🙏", "✍️", "💅", "🤳", "💪", "🦾", "🫶",
      "👀", "👁", "👅", "👄", "🧠", "🫀", "🫁", "🦷", "🦴", "👤",
    ],
  },
  {
    id: "hearts",
    label: tr("EmojiPicker459"),
    icon: "heart",
    emojis: [
      "❤️", "🧡", "💛", "💚", "💙", "💜", "🖤", "🤍", "🤎", "💔",
      "❣️", "💕", "💞", "💓", "💗", "💖", "💘", "💝", "💟", "♥️",
      "💋", "🌹", "🌷", "🌺", "🌸", "🌼", "🌻", "💐", "💫", "⭐",
      "🌟", "✨", "⚡", "🔥", "💥", "💦", "💨", "🎉", "🎊", "🎁",
    ],
  },
  {
    id: "animals",
    label: tr("EmojiPicker460"),
    icon: "sparkles",
    emojis: [
      "🐶", "🐱", "🐭", "🐹", "🐰", "🦊", "🐻", "🐼", "🐨", "🐯",
      "🦁", "🐮", "🐷", "🐸", "🐵", "🙈", "🙉", "🙊", "🐔", "🐧",
      "🐦", "🐤", "🦆", "🦅", "🦉", "🦇", "🐺", "🐗", "🐴", "🦄",
      "🐝", "🐛", "🦋", "🐌", "🐞", "🐢", "🐍", "🦎", "🐙", "🦑",
      "🦐", "🦀", "🐡", "🐠", "🐟", "🐬", "🐳", "🐋", "🦈", "🐊",
    ],
  },
  {
    id: "food",
    label: tr("EmojiPicker461"),
    icon: "image",
    emojis: [
      "🍏", "🍎", "🍐", "🍊", "🍋", "🍌", "🍉", "🍇", "🍓", "🫐",
      "🍈", "🍒", "🍑", "🥭", "🍍", "🥥", "🥝", "🍅", "🍆", "🥑",
      "🥦", "🥬", "🥒", "🌶", "🌽", "🥕", "🧄", "🧅", "🥔", "🍠",
      "🥐", "🍞", "🥖", "🥨", "🧀", "🥚", "🍳", "🧇", "🥞", "🍔",
      "🍟", "🍕", "🌭", "🥪", "🌮", "🌯", "🥗", "🍝", "🍜", "🍲",
      "🍣", "🍤", "🍙", "🍚", "🍦", "🍰", "🎂", "🍫", "🍬", "🍭",
      "☕", "🍵", "🧃", "🥤", "🍺", "🍻", "🥂", "🍷", "🍸", "🍹",
    ],
  },
  {
    id: "activity",
    label: tr("EmojiPicker462"),
    icon: "music",
    emojis: [
      "⚽", "🏀", "🏈", "⚾", "🥎", "🎾", "🏐", "🏉", "🥏", "🎱",
      "🏓", "🏸", "🥊", "🥋", "🎯", "⛳", "🏹", "🎣", "🤿", "🎽",
      "🎿", "🛷", "🥌", "🎮", "🕹", "🎲", "🧩", "🎰", "🎳", "🎼",
      "🎵", "🎶", "🎤", "🎧", "🎷", "🎸", "🎹", "🎺", "🥁", "🎬",
      "🏆", "🥇", "🥈", "🥉", "🏅", "🎖", "🎗", "🎫", "🎟", "🎪",
    ],
  },
  {
    id: "travel",
    label: tr("EmojiPicker463"),
    icon: "phone",
    emojis: [
      "🚗", "🚕", "🚙", "🚌", "🚎", "🏎", "🚓", "🚑", "🚒", "🚐",
      "🚚", "🚛", "🚜", "🛴", "🚲", "🛵", "🏍", "🚨", "🚔", "🚍",
      "✈️", "🛫", "🛬", "🚀", "🛸", "🚁", "⛵", "🚤", "🛳", "🚢",
      "🏠", "🏡", "🏢", "🏥", "🏦", "🏨", "🏫", "⛪", "🕌", "🏰",
      "🗼", "🗽", "🎡", "🎢", "🌋", "🏔", "🏕", "🏖", "🏝", "🌍",
    ],
  },
  {
    id: "objects",
    label: tr("EmojiPicker464"),
    icon: "file",
    emojis: [
      "💡", "🔦", "🕯", "🔥", "💻", "🖥", "⌨️", "🖱", "💾", "💿",
      "📱", "☎️", "📞", "📟", "📠", "📺", "📷", "📸", "📹", "🎥",
      "📚", "📖", "📝", "✏️", "🖊", "🖋", "📎", "📌", "📍", "🔗",
      "🔒", "🔓", "🔑", "🗝", "🔨", "🪓", "⛏", "🔧", "🪛", "🔩",
      "⚙️", "🧰", "🧲", "🔬", "🔭", "💊", "💉", "🧪", "🧬", "🩺",
      "💰", "💳", "💎", "⚖️", "🛒", "🎁", "📦", "📫", "📮", "📅",
    ],
  },
  {
    id: "symbols",
    label: tr("EmojiPicker465"),
    icon: "info",
    emojis: [
      "✅", "❌", "❓", "❗", "‼️", "⁉️", "💯", "🔥", "⚠️", "🚫",
      "⛔", "📛", "♻️", "🆗", "🆕", "🆒", "🆓", "🔴", "🟠", "🟡",
      "🟢", "🔵", "🟣", "⚫", "⚪", "🟥", "🟧", "🟨", "🟩", "🟦",
      "🟪", "⬛", "⬜", "🔶", "🔷", "🔸", "🔹", "🔺", "🔻", "💠",
      "➡️", "⬅️", "⬆️", "⬇️", "↩️", "↪️", "🔄", "🔃", "🔁", "🔀",
      "➕", "➖", "➗", "✖️", "♾", "💲", "💱", "™️", "©️", "®️",
    ],
  },
]; }
let GROUPS: { id: string; label: string; icon: IconName; emojis: string[] }[] = makeGROUPS();
subscribeLanguage(() => { GROUPS = makeGROUPS(); });

export default function EmojiPicker({
  onPick,
  onClose,
}: {
  onPick: (emoji: string) => void;
  onClose: () => void;
}) {
  const [group, setGroup] = useState(GROUPS[0].id);
  const active = GROUPS.find((g) => g.id === group) ?? GROUPS[0];

  return (
    <div className="emoji-picker" role="dialog" aria-label={tr("EmojiPicker466")}>
      <div className="emoji-tabs">
        {GROUPS.map((g) => (
          <button
            key={g.id}
            type="button"
            className={`emoji-tab ${g.id === group ? "active" : ""}`}
            title={g.label}
            onClick={() => setGroup(g.id)}
          >
            <Icon name={g.icon} size={16} />
          </button>
        ))}
        <button type="button" className="emoji-close" title={tr("CallStartModal216")} onClick={onClose}>
          <Icon name="x" size={14} />
        </button>
      </div>
      <div className="emoji-grid">
        {active.emojis.map((emoji, index) => (
          <button
            key={`${emoji}-${index}`}
            type="button"
            className="emoji-cell"
            onClick={() => onPick(emoji)}
          >
            {emoji}
          </button>
        ))}
      </div>
    </div>
  );
}
