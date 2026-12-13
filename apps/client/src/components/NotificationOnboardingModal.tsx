/**
 * First-login notification prompt. Shown once per installation until the user
 * either enables notifications or chooses «Позже»; the choice is stored in the
 * local `settings` table (`notification_onboarding_done`).
 */
export default function NotificationOnboardingModal({
  onEnable,
  onLater,
}: {
  onEnable: () => void | Promise<void>;
  onLater: () => void;
}) {
  return (
    <div className="modal-backdrop">
      <div className="modal notification-onboarding">
        <div className="modal-head">
          <h3>Включите уведомления</h3>
        </div>
        <p className="muted">
          Чтобы не пропускать новые сообщения, приглашения и входящие звонки,
          даже когда приложение свернуто.
        </p>
        <div className="profile-actions">
          <button type="button" className="primary" onClick={() => void onEnable()}>
            Включить
          </button>
          <button type="button" className="ghost" onClick={onLater}>
            Позже
          </button>
        </div>
      </div>
    </div>
  );
}
