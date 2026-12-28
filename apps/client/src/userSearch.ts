import type { invoke } from "./bridge";
import type { DirectorySearchResult, GroupInviteInfo, UserSearchResult } from "./types";

export function mergeUserResults(local: UserSearchResult[], directory: DirectorySearchResult[]) {
  // Case is significant in canonical identities, even when search ignores it.
  const seen = new Set(local.map(row => row.username));
  const merged = [...local];
  for (const row of directory) {
    if (seen.has(row.canonical_address)) continue;
    seen.add(row.canonical_address);
    merged.push({
      user_id: `remote:${row.canonical_address}`,
      username: row.canonical_address,
      display_name: row.display_name?.trim() || row.username,
      avatar_id: null,
      avatar_hash: row.avatar_hash ?? null,
      node_id: row.node_id,
      node_name: row.node_name,
    });
  }
  return merged;
}

export async function inviteUsers(chatId: string, selected: UserSearchResult[], send: typeof invoke) {
  // A directory row's synthetic ID is only a UI key. The server resolves its address.
  const userIds: string[] = [];
  for (const user of selected) {
    if (user.node_id) await send("add_member", { chatId, username: user.username });
    else userIds.push(user.user_id);
  }
  if (userIds.length) return send<GroupInviteInfo[]>("invite_to_group", { chatId, userIds });
}
