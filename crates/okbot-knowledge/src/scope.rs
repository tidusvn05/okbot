//! Visibility of the bundle for one requester (design §5.3).

use okbase::{MetaFilter, Scope};
use okbot_core::Requester;

use crate::paths;

/// The scope for `who`: shared folders, the room's notes, tasks, artifacts and workspace items,
/// and the user's own profile, notes, tasks and artifacts. Artifact versions are never indexed
/// (`.okbaseignore`), so only their titles and summaries are found.
///
/// okbase's `deny` always wins over `allow`, so the scope is an allow-list: memory of other users
/// and rooms simply never matches.
pub(crate) fn for_requester(who: &Requester) -> Scope {
    let channel = &who.conversation.channel;
    let mut patterns: Vec<String> = paths::SHARED_DIRS
        .iter()
        .map(|d| (*d).to_string())
        .collect();
    let mut owned = vec![paths::room_dir(channel, &who.conversation.room)];
    owned.extend(paths::personal_dirs(who));
    for area in ["tasks", "notes", "artifacts", "workspaces"] {
        let dirs: Vec<String> = owned.iter().map(|d| paths::in_area(area, d)).collect();
        patterns.extend(dirs);
    }
    patterns.extend(owned);
    build(&patterns, who.internal)
}

/// Shared folders only (no personal or room memory), for the catalog and tool descriptions.
pub(crate) fn shared() -> Scope {
    let patterns: Vec<String> = paths::SHARED_DIRS
        .iter()
        .map(|d| (*d).to_string())
        .collect();
    build(&patterns, false)
}

/// Matches nothing (unknown or expired run tokens).
pub(crate) fn nothing() -> Scope {
    build(&["__okbot_no_access__".to_string()], false)
}

fn build(patterns: &[String], internal: bool) -> Scope {
    let mut scope = Scope::all();
    for pattern in patterns {
        // Patterns come from fixed folders and `paths::segment`, which only yields valid globs.
        scope = scope
            .allow(pattern)
            .expect("okbot builds valid scope patterns");
    }
    if internal {
        scope
    } else {
        scope.filter(MetaFilter::not_audience("private"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use okbot_core::{ConversationKey, UserRef};

    fn who(user: &str, room: &str) -> Requester {
        Requester {
            conversation: ConversationKey::room("zalo:shop".parse().unwrap(), room),
            user: UserRef {
                id: user.into(),
                display_name: user.into(),
                is_bot: false,
            },
            internal: false,
            person: None,
            personal: true,
        }
    }

    #[test]
    fn requester_sees_own_memory_only() {
        let s = for_requester(&who("u1", "r1"));
        assert!(s.permits_path("knowledge/getting-started"));
        assert!(s.permits_path("memory/global/team-lunch"));
        assert!(s.permits_path("memory/users/zalo-shop/u1"));
        assert!(s.permits_path("memory/users/zalo-shop/u1/coffee"));
        assert!(s.permits_path("memory/rooms/zalo-shop/r1/notes"));
        assert!(!s.permits_path("memory/users/zalo-shop/u2"));
        assert!(
            !s.permits_path("memory/users/zalo-shop/u10"),
            "prefix must not leak"
        );
        assert!(!s.permits_path("memory/rooms/zalo-shop/r2/notes"));
        assert!(!s.permits_path("secrets/x"));
        assert!(s.permits_path("tasks/users/zalo-shop/u1/t-abc123"));
        assert!(s.permits_path("tasks/rooms/zalo-shop/r1/t-abc123"));
        assert!(!s.permits_path("tasks/users/zalo-shop/u2/t-abc123"));
        assert!(!s.permits_path("tasks/rooms/zalo-shop/r2/t-abc123"));
        assert!(s.permits_path("notes/users/zalo-shop/u1/2026/2026-10-14"));
        assert!(!s.permits_path("notes/users/zalo-shop/u2/2026/2026-10-14"));
        assert!(s.permits_path("artifacts/users/zalo-shop/u1/a-23456789ab"));
        assert!(s.permits_path("artifacts/rooms/zalo-shop/r1/a-23456789ab"));
        assert!(!s.permits_path("artifacts/users/zalo-shop/u2/a-23456789ab"));
        assert!(!s.permits_path("artifacts/rooms/zalo-shop/r2/a-23456789ab"));
    }

    #[test]
    fn linked_accounts_share_personal_memory() {
        let mut zalo = who("u1", "r1");
        let discord_user: okbot_core::ChannelId = "discord:main".parse().unwrap();
        zalo.person = Some(okbot_core::Person {
            id: "luan".into(),
            accounts: vec![
                (zalo.conversation.channel.clone(), "u1".into()),
                (discord_user, "d9".into()),
            ],
        });
        let s = for_requester(&zalo);
        assert!(s.permits_path("memory/people/luan"));
        assert!(s.permits_path("memory/people/luan/coffee"));
        assert!(s.permits_path("memory/users/zalo-shop/u1/old-note"));
        assert!(s.permits_path("memory/users/discord-main/d9/old-note"));
        assert!(!s.permits_path("memory/people/minh"));
        assert!(s.permits_path("tasks/people/luan/t-abc123"));
        assert!(!s.permits_path("tasks/people/minh/t-abc123"));
        assert!(
            !s.permits_path("memory/people/luana"),
            "prefix must not leak"
        );
        assert!(!s.permits_path("memory/users/zalo-shop/u2"));
    }

    #[test]
    fn group_chats_reach_no_personal_folder() {
        let mut group = who("u1", "g1");
        group.personal = false;
        group.person = Some(okbot_core::Person {
            id: "owner".into(),
            accounts: vec![(group.conversation.channel.clone(), "u1".into())],
        });
        let s = for_requester(&group);
        assert!(s.permits_path("memory/rooms/zalo-shop/g1/notes"));
        assert!(s.permits_path("tasks/rooms/zalo-shop/g1/t-abc123"));
        assert!(s.permits_path("memory/global/team-lunch"));
        for personal in [
            "memory/people/owner",
            "memory/people/owner/coffee",
            "memory/users/zalo-shop/u1/coffee",
            "tasks/people/owner/t-abc123",
            "notes/people/owner/2026/2026-10-14",
        ] {
            assert!(!s.permits_path(personal), "{personal}");
        }
    }

    #[test]
    fn shared_and_nothing() {
        assert!(shared().permits_path("system/privacy"));
        assert!(!shared().permits_path("memory/users/zalo-shop/u1"));
        assert!(!nothing().permits_path("system/privacy"));
    }
}
