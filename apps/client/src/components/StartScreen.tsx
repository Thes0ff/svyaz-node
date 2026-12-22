// First-run landing: three honest paths into «Связь» (stage 1C).
//
// It is shown only when nothing is known yet — no session, no pinned node and
// no invite deep link — so an existing user still lands on the login form after
// one launch. The cards themselves come from `startScreenCards`, which keeps the
// desktop-only «создать сервер» rule testable without a DOM.

import BrandLogo from "./BrandLogo";
import SshDeploy from "./SshDeploy";
import type { SetupLink } from "../nodeSetup";
import Icon from "./Icon";
import type { IconName } from "./Icon";
import { startScreenCards, type StartPath } from "../localServer";

const ICONS: Record<StartPath, IconName> = {
  invited: "user-plus",
  connect: "globe",
  create: "cloud",
};

export default function StartScreen({
  desktop,
  onPick,
  onSetup,
}: {
  desktop: boolean;
  onPick: (path: StartPath) => void;
  onSetup: (link: SetupLink) => void;
}) {
  const cards = startScreenCards(desktop);
  return (
    <div className="login start-screen">
      <div className="login-card start-card-shell">
        <div className="login-brand">
          <BrandLogo size={48} />
          <div>
            <h1>Связь</h1>
            <p className="muted small">
              Лёгкий мессенджер со своим узлом: переписка, файлы и звонки без
              чужого облака.
            </p>
          </div>
        </div>

        <div className="start-cards">
          {cards.map((card) => (
            <button
              key={card.id}
              type="button"
              className={`start-card${card.disabled ? " disabled" : ""}`}
              disabled={card.disabled}
              onClick={() => {
                if (!card.disabled) onPick(card.id);
              }}
            >
              <span className="start-card-icon">
                <Icon name={ICONS[card.id]} size={20} />
              </span>
              <span className="start-card-body">
                <span className="start-card-title">{card.title}</span>
                <span className="muted small">{card.note ?? card.text}</span>
              </span>
              {!card.disabled && (
                <span className="start-card-arrow">
                  <Icon name="chevron-right" size={18} />
                </span>
              )}
            </button>
          ))}
          <SshDeploy onSetup={onSetup} />
        </div>

        <p className="muted small start-foot">
          Узел — это ваш сервер. Сообщения шифруются на устройствах, а сервер
          видит только маршрутизацию.
        </p>
      </div>
    </div>
  );
}
