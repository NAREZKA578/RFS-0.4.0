//! Бан-лист (этап 3, план `server-interface-plan.md`, раздел 6.2/9).
//! Хранит идентификаторы, которым запрещён вход на сервер: Steam ID (после
//! входа через Steam) или сетевой адрес (до Steam). Файл лежит рядом с
//! конфигом, переживает перезапуск, читается при подключении каждого игрока.
//! Токены управления и секреты игроков никогда не попадают в бан-лист.

use super::clock::format_now;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

/// Запись бан-листа: цель (Steam ID или адрес), причина, кто и когда выдал бан.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BanEntry {
    pub target: String,
    pub reason: String,
    pub banned_by: String,
    pub banned_at: String,
}

/// Бан-лист: цель → запись бан. HashMap даёт O(1) проверку при входе.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BanList {
    pub banned: HashMap<String, BanEntry>,
}

impl BanList {
    /// Загружает бан-лист из файла. Если файла нет — создаёт пустой.
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            let empty = Self {
                banned: HashMap::new(),
            };
            empty
                .save(path)
                .with_context(|| format!("creating the ban list file {}", path.display()))?;
            return Ok(empty);
        }
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading the ban list from {}", path.display()))?;
        let list: Self =
            serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        Ok(list)
    }

    /// Сохраняет бан-лист в файл.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("creating {}", parent.display()))?;
            }
        }
        let text = serde_json::to_string_pretty(self).context("serializing the ban list")?;
        // Atomic: a crash mid-write must not leave a truncated list that
        // refuses every honest player at the next start.
        super::atomic_file::write_atomic(path, text.as_bytes())
            .with_context(|| format!("writing {}", path.display()))?;
        Ok(())
    }

    /// `true` когда цель находится в бан-листе.
    ///
    /// An exact match is the whole answer for a Steam ID or a name. A network
    /// peer, however, arrives as `ip:port` and that port is ephemeral: a ban
    /// stored with the port it was typed with would refuse exactly one
    /// reconnect, and a ban stored as the bare address would never match the
    /// peer's full form. When both sides are address-shaped, the host is the
    /// identity and the port is not compared.
    pub fn is_banned(&self, target: &str) -> bool {
        if self.banned.contains_key(target) {
            return true;
        }
        let Some(host) = host_of(target) else {
            return false;
        };
        self.banned
            .keys()
            .any(|stored| host_of(stored) == Some(host))
    }

    /// Добавляет (или обновляет) запись бан. Возвращает `true` когда это
    /// новый бан, `false` когда цель уже была забанена (запись обновляется).
    pub fn ban(&mut self, target: String, reason: String, banned_by: String) -> bool {
        let is_new = !self.banned.contains_key(&target);
        self.banned.insert(
            target.clone(),
            BanEntry {
                target,
                reason,
                banned_by,
                banned_at: format_now(),
            },
        );
        is_new
    }

    /// Убирает цель из бан-листа. `true` когда цель была в списке.
    ///
    /// The same identity rule as [`Self::is_banned`]: an exact key first (a
    /// Steam ID or a name), then every address-shaped entry on the same host.
    /// Removing only the exact key meant `unban 10.1.2.3` could not lift a ban
    /// stored as `10.1.2.3:7777`, even though that ban was what refused the
    /// connection.
    pub fn unban(&mut self, target: &str) -> bool {
        if self.banned.remove(target).is_some() {
            return true;
        }
        let Some(host) = host_of(target) else {
            return false;
        };
        let before = self.banned.len();
        self.banned
            .retain(|stored, _| host_of(stored) != Some(host));
        self.banned.len() != before
    }

    /// Все записи бан-листа, отсортированные по цели (для детерминированного вывода).
    pub fn entries(&self) -> Vec<&BanEntry> {
        let mut entries: Vec<&BanEntry> = self.banned.values().collect();
        entries.sort_by(|a, b| a.target.cmp(&b.target));
        entries
    }

    pub fn len(&self) -> usize {
        self.banned.len()
    }

    pub fn is_empty(&self) -> bool {
        self.banned.is_empty()
    }
}

/// The host half of an address-shaped target: `ip:port` or a bare IP.
/// `None` for a Steam ID, a name or anything else that is not an address.
fn host_of(target: &str) -> Option<std::net::IpAddr> {
    target
        .parse::<std::net::SocketAddr>()
        .map(|addr| addr.ip())
        .or_else(|_| target.parse::<std::net::IpAddr>())
        .ok()
}

#[cfg(test)]
mod banlist_tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_path(name: &str) -> std::path::PathBuf {
        let base = std::env::temp_dir().join(format!(
            "rfs_server_banlist_tests_{}_{}",
            name,
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock is before epoch")
                .as_nanos()
        ));
        std::fs::create_dir_all(&base).expect("temp dir is creatable");
        base.join("bans.json")
    }

    #[test]
    fn empty_list_is_not_banned() {
        let list = BanList::default();
        assert!(!list.is_banned("steam:123"));
        assert!(list.is_empty());
    }

    #[test]
    fn ban_and_unban() {
        let mut list = BanList::default();
        assert!(list.ban("steam:123".into(), "griefing".into(), "admin".into()));
        assert!(list.is_banned("steam:123"));
        // Re-ban is not new.
        assert!(!list.ban("steam:123".into(), "spam".into(), "admin2".into()));
        assert!(list.is_banned("steam:123"));
        assert_eq!(list.entries().len(), 1);
        assert!(list.unban("steam:123"));
        assert!(!list.is_banned("steam:123"));
        assert!(!list.unban("steam:123"));
        assert!(list.is_empty());
    }

    #[test]
    fn save_and_load_survives_restart() {
        let path = temp_path("persist");
        let mut list = BanList::default();
        list.ban("steam:456".into(), "cheating".into(), "console".into());
        list.save(&path).expect("the ban list saves");

        let loaded = BanList::load(&path).expect("the ban list loads");
        assert!(loaded.is_banned("steam:456"));
        assert_eq!(loaded.entries()[0].reason, "cheating");
        assert_eq!(loaded.entries()[0].banned_by, "console");
    }

    #[test]
    fn missing_file_creates_empty_list() {
        let path = temp_path("missing");
        assert!(!path.exists());
        let list = BanList::load(&path).expect("missing file creates empty list");
        assert!(path.exists(), "the first start must leave a ban list file");
        assert!(list.is_empty());
    }

    /// A peer arrives as `ip:port`; the ban list may hold the bare address.
    /// The ephemeral port must not make the ban miss.
    #[test]
    fn a_peer_address_matches_a_ban_on_its_host() {
        let mut list = BanList::default();
        list.ban("127.0.0.1".into(), "test".into(), "console".into());
        assert!(list.is_banned("127.0.0.1:40000"));
        assert!(
            list.is_banned("127.0.0.1:40001"),
            "a reconnect gets a new port; the ban must survive it"
        );
        assert!(!list.is_banned("127.0.0.2:40000"));
    }

    /// The other direction: the operator copied a full endpoint into `ban`.
    /// The next reconnect has a different port, so the stored port cannot be
    /// part of the identity.
    #[test]
    fn a_ban_stored_with_a_port_still_covers_the_next_port() {
        let mut list = BanList::default();
        list.ban("10.1.2.3:7777".into(), "test".into(), "console".into());
        assert!(list.is_banned("10.1.2.3:7777"));
        assert!(list.is_banned("10.1.2.3:8888"));
        assert!(!list.is_banned("10.1.2.4:7777"));
    }

    /// The address rule must not loosen the non-address keys: a Steam ID is
    /// matched exactly, never by prefix or host parsing.
    #[test]
    fn a_steam_id_is_still_matched_exactly() {
        let mut list = BanList::default();
        list.ban("steam:123".into(), "test".into(), "console".into());
        assert!(list.is_banned("steam:123"));
        assert!(!list.is_banned("steam:124"));
        assert!(!list.is_banned("steam:123:456"));
    }

    /// Removing must use the same identity as checking: a ban stored with a
    /// port is lifted by the bare host, and a Steam ID stays exact.
    #[test]
    fn unban_uses_the_same_host_rule_as_is_banned() {
        let mut list = BanList::default();
        list.ban("10.1.2.3:7777".into(), "test".into(), "console".into());
        assert!(list.is_banned("10.1.2.3:8888"));
        assert!(
            list.unban("10.1.2.3"),
            "the ban that refuses the host must be liftable by the host"
        );
        assert!(list.is_empty());

        list.ban("steam:123".into(), "test".into(), "console".into());
        assert!(!list.unban("steam:124"), "a Steam ID is matched exactly");
        assert!(list.is_banned("steam:123"));
        assert!(list.unban("steam:123"));
    }

    #[test]
    fn ipv6_hosts_compare_by_their_bare_form() {
        let mut list = BanList::default();
        list.ban("::1".into(), "test".into(), "console".into());
        assert!(list.is_banned("[::1]:9000"));
        assert!(!list.is_banned("[::2]:9000"));
    }

    /// A ban file that cannot be parsed must refuse loudly: treating it as an
    /// empty list would unban everyone on the next start.
    #[test]
    fn a_broken_file_is_refused_with_its_path() {
        let path = temp_path("broken");
        std::fs::write(&path, "not a ban list").expect("fixture file is writable");
        let err = BanList::load(&path).expect_err("an unparseable ban list must refuse");
        assert!(
            format!("{err:#}").contains(&path.to_string_lossy().to_string()),
            "the refusal must name the file: {err:#}"
        );
    }

    /// Re-banning an existing target is an update: one entry, the newest
    /// reason and author. A second entry or a stale reason would make the
    /// list lie about why someone is banned.
    #[test]
    fn re_banning_updates_the_reason_and_the_author() {
        let mut list = BanList::default();
        assert!(list.ban("steam:1".into(), "first".into(), "a".into()));
        assert!(
            !list.ban("steam:1".into(), "second".into(), "b".into()),
            "an existing target is an update, not a new ban"
        );
        assert_eq!(list.len(), 1);
        let entry = &list.entries()[0];
        assert_eq!(entry.reason, "second");
        assert_eq!(entry.banned_by, "b");
    }

    #[test]
    fn entries_are_sorted_by_target() {
        let mut list = BanList::default();
        list.ban("steam:b".into(), "r".into(), "a".into());
        list.ban("steam:a".into(), "r".into(), "a".into());
        list.ban("steam:c".into(), "r".into(), "a".into());
        let targets: Vec<String> = list.entries().iter().map(|e| e.target.clone()).collect();
        assert_eq!(targets, vec!["steam:a", "steam:b", "steam:c"]);
    }
}
