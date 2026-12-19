import { useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "../bridge";
import type { DirectorySearchResult, UserSearchResult } from "../types";
import Avatar from "./Avatar";
import Icon from "./Icon";

/** A directory row becomes a pickable entry whose `username` is already the
 * canonical `name@node` address, so the same picker can add a remote member. */
function directoryRow(row: DirectorySearchResult): UserSearchResult {
  return {
    user_id: `remote:${row.canonical_address}`,
    username: row.canonical_address,
    display_name: row.display_name || row.username,
    avatar_id: null,
    avatar_hash: row.avatar_hash ?? null,
    node_id: row.node_id,
    node_name: row.node_name,
  };
}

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
      // Local accounts and the federated nickname directory are searched in
      // parallel. A node that does not answer the directory (federation off) is
      // not an error: the local list still works.
      const request = value
        ? Promise.all([
            invoke<UserSearchResult[]>("search_users", { query: value, limit: 30 }),
            invoke<DirectorySearchResult[]>("directory_search", { query: value }).catch(
              () => [] as DirectorySearchResult[],
            ),
          ]).then(([local, remote]) => {
            const seen = new Set(local.map((row) => row.username.toLowerCase()));
            const merged = [...local];
            for (const row of remote) {
              if (seen.has(row.canonical_address.toLowerCase())) continue;
              seen.add(row.canonical_address.toLowerCase());
              merged.push(directoryRow(row));
            }
            return merged;
          })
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
              {user.node_id && (
                <span className="node-badge" title={`Узел ${user.node_name || user.node_id}`}>
                  {user.node_name || "узел"}
                </span>
              )}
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
                  user={user}
                  avatarId={user.avatar_id}
                  hash={user.avatar_hash}
                  name={user.username}
                />
                <span className="user-picker-main">
                  <span className="user-picker-name">{user.display_name || user.username}</span>
                  <span className="muted small">
                    @{user.username}
                    {user.node_id && (
                      <span className="node-badge" title={`Узел ${user.node_name || user.node_id}`}>
                        {user.node_name || "другой узел"}
                      </span>
                    )}
                  </span>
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
