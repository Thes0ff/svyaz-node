import { useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "../bridge";
import type { UserSearchResult } from "../types";
import Avatar from "./Avatar";
import Icon from "./Icon";

/**
 * Shared “add people” picker: server-side search by username/display name,
 * selected-user chips and recent contacts when the field is empty. Used both by
 * “New group” and by “Invite members” inside an existing group.
 */
export default function UserPicker({
  selected,
  onChange,
  existingMemberIds,
  pendingInviteUserIds,
  placeholder = "Поиск по имени или @никнейму",
}: {
  selected: UserSearchResult[];
  onChange: (next: UserSearchResult[]) => void;
  existingMemberIds?: string[];
  pendingInviteUserIds?: string[];
  placeholder?: string;
}) {
  const [query, setQuery] = useState("");
  const [results, setResults] = useState<UserSearchResult[]>([]);
  const [loading, setLoading] = useState(false);
  const [hint, setHint] = useState<string | null>(null);
  const seqRef = useRef(0);

  const existing = useMemo(() => new Set(existingMemberIds ?? []), [existingMemberIds]);
  const pending = useMemo(() => new Set(pendingInviteUserIds ?? []), [pendingInviteUserIds]);
  const picked = useMemo(() => new Set(selected.map((user) => user.user_id)), [selected]);

  useEffect(() => {
    const value = query.trim();
    const seq = seqRef.current + 1;
    seqRef.current = seq;
    setHint(null);
    setLoading(true);
    const handle = window.setTimeout(() => {
      const request = value
        ? invoke<UserSearchResult[]>("search_users", { query: value, limit: 30 })
        : invoke<UserSearchResult[]>("recent_contacts");
      void request
        .then((rows) => {
          if (seqRef.current !== seq) return;
          setResults(rows);
        })
        .catch((err) => {
          if (seqRef.current !== seq) return;
          setResults([]);
          setHint(String(err));
        })
        .finally(() => {
          if (seqRef.current === seq) setLoading(false);
        });
    }, value ? 250 : 0);
    return () => window.clearTimeout(handle);
  }, [query]);

  function toggle(user: UserSearchResult) {
    if (existing.has(user.user_id) || pending.has(user.user_id)) return;
    if (picked.has(user.user_id)) {
      onChange(selected.filter((item) => item.user_id !== user.user_id));
    } else {
      onChange([...selected, user]);
    }
  }

  return (
    <div className="user-picker">
      {selected.length > 0 && (
        <div className="chips user-picker-chips">
          {selected.map((user) => (
            <span className="chip" key={user.user_id}>
              {user.display_name || user.username}
              <span className="muted small"> @{user.username}</span>
              <button
                type="button"
                aria-label={`Убрать ${user.username}`}
                onClick={() => onChange(selected.filter((item) => item.user_id !== user.user_id))}
              >
                <Icon name="x" size={12} />
              </button>
            </span>
          ))}
        </div>
      )}

      <div className="user-picker-search">
        <span className="user-picker-search-icon" aria-hidden="true">
          <Icon name="search" size={14} />
        </span>
        <input
          value={query}
          placeholder={placeholder}
          spellCheck={false}
          autoCapitalize="none"
          onChange={(event) => setQuery(event.target.value)}
        />
        {query && (
          <button type="button" className="icon" aria-label="Очистить" onClick={() => setQuery("")}>
            <Icon name="x" size={14} />
          </button>
        )}
      </div>

      {!query.trim() && <div className="muted small user-picker-caption">Недавние контакты</div>}

      <div className="user-picker-results">
        {loading && <div className="muted small">Поиск…</div>}
        {!loading && results.length === 0 && !hint && (
          <div className="muted small">
            {query.trim() ? "Никого не нашли." : "Пока нет недавних контактов — начните вводить имя."}
          </div>
        )}
        {hint && <div className="error small">{hint}</div>}
        {!loading &&
          results.map((user) => {
            const isMember = existing.has(user.user_id);
            const isPending = pending.has(user.user_id);
            const isPicked = picked.has(user.user_id);
            return (
              <button
                type="button"
                key={user.user_id}
                className={`user-picker-row ${isPicked ? "picked" : ""}`}
                disabled={isMember || isPending}
                onClick={() => toggle(user)}
              >
                <Avatar
                  className="user-picker-avatar"
                  avatarId={user.avatar_id}
                  hash={user.avatar_hash}
                  name={user.username}
                />
                <span className="user-picker-main">
                  <span className="user-picker-name">{user.display_name || user.username}</span>
                  <span className="muted small">@{user.username}</span>
                </span>
                <span className="user-picker-state">
                  {isMember ? (
                    "Уже в группе"
                  ) : isPending ? (
                    "Приглашён"
                  ) : isPicked ? (
                    <Icon name="check" size={14} />
                  ) : (
                    <Icon name="plus" size={14} />
                  )}
                </span>
              </button>
            );
          })}
      </div>
    </div>
  );
}
