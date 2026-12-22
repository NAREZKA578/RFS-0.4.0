//! The interface language and its dictionary.
//!
//! The UI is authored in English and translated at publication time: one
//! dictionary, one hook, so a new string is translated by adding an entry here
//! rather than by touching every builder.
//!
//! # Keys, interpolation, fallback
//!
//! Every entry has a stable key, an English source and a Russian line. Older
//! call sites pass the English text itself; for them the key *is* the English
//! text, which is why [`translate`] accepts either. New strings use dotted keys
//! and [`tr_args`] fills `{placeholders}`. A key with no Russian line falls
//! back to English; an unknown key falls back to the key, never to a panic or
//! an empty string.

/// Which language the interface speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum Locale {
    #[default]
    English,
    Russian,
}

impl Locale {
    pub const ALL: [Self; 2] = [Self::English, Self::Russian];

    /// The name shown in the settings row, in the language itself.
    pub fn name(self) -> &'static str {
        match self {
            Self::English => "ENGLISH",
            Self::Russian => "РУССКИЙ",
        }
    }

    /// The other language, for the toggle.
    pub fn next(self) -> Self {
        match self {
            Self::English => Self::Russian,
            Self::Russian => Self::English,
        }
    }
}

/// One dictionary entry: `(key, english, russian)`.
///
/// `key` is the stable identity; for entries migrated from the old
/// English→Russian table it is the English text, so every old call site keeps
/// working unchanged. An empty Russian string means "not translated yet" and
/// falls back to English.
type Entry = (&'static str, &'static str, &'static str);

/// The interface dictionary.
///
/// Only whole static strings are translated. Dynamic text (a percentage, a
/// server's name, a player's chat line) passes through unchanged, which is
/// what keeps the dictionary safe: an unknown string is never mangled.
static ENTRIES: &[Entry] = &[
    // Chrome and navigation.
    ("SETTINGS", "SETTINGS", "НАСТРОЙКИ"),
    ("BACK", "BACK", "НАЗАД"),
    ("PLAY", "PLAY", "ИГРАТЬ"),
    ("QUIT", "QUIT", "ВЫХОД"),
    ("RESUME", "RESUME", "ПРОДОЛЖИТЬ"),
    ("DISCONNECT", "DISCONNECT", "ОТКЛЮЧИТЬСЯ"),
    ("EXIT", "EXIT", "ВЫХОД"),
    ("SAY:", "SAY:", "СООБЩЕНИЕ:"),
    // Settings categories.
    ("GAMEPLAY", "GAMEPLAY", "ИГРА"),
    ("AUDIO", "AUDIO", "ЗВУК"),
    ("VIDEO", "VIDEO", "ГРАФИКА"),
    ("CONTROLS", "CONTROLS", "УПРАВЛЕНИЕ"),
    // Settings content.
    ("ENVIRONMENT", "ENVIRONMENT", "ОКРУЖЕНИЕ"),
    ("WAVE HEIGHT", "WAVE HEIGHT", "ВЫСОТА ВОЛН"),
    ("SEA STATE", "SEA STATE", "СОСТОЯНИЕ МОРЯ"),
    ("INTERFACE", "INTERFACE", "ИНТЕРФЕЙС"),
    ("LANGUAGE", "LANGUAGE", "ЯЗЫК"),
    ("LANGUAGE: ENGLISH", "LANGUAGE: ENGLISH", "ЯЗЫК: АНГЛИЙСКИЙ"),
    ("LANGUAGE: РУССКИЙ", "LANGUAGE: РУССКИЙ", "ЯЗЫК: РУССКИЙ"),
    ("COMPASS: BOTTOM", "COMPASS: BOTTOM", "КОМПАС: СНИЗУ"),
    ("COMPASS: TOP", "COMPASS: TOP", "КОМПАС: СВЕРХУ"),
    ("ENGLISH", "ENGLISH", "АНГЛИЙСКИЙ"),
    ("РУССКИЙ", "РУССКИЙ", "РУССКИЙ"),
    (
        "EDGE SMOOTHING (FXAA)",
        "EDGE SMOOTHING (FXAA)",
        "СГЛАЖИВАНИЕ КРАЁВ (FXAA)",
    ),
    ("BLOOM", "BLOOM", "СВЕЧЕНИЕ"),
    (
        "ENTER TOGGLES; CHANGES APPLY TO THE LIVE FRAME.",
        "ENTER TOGGLES; CHANGES APPLY TO THE LIVE FRAME.",
        "ENTER ПЕРЕКЛЮЧАЕТ; ИЗМЕНЕНИЯ ПРИМЕНЯЮТСЯ СРАЗУ.",
    ),
    (
        "LEFT/RIGHT ADJUSTS THE FOCUSED CONTROL.",
        "LEFT/RIGHT ADJUSTS THE FOCUSED CONTROL.",
        "←/→ РЕГУЛИРУЕТ ВЫБРАННЫЙ ЭЛЕМЕНТ.",
    ),
    (
        "LEFT/RIGHT ADJUSTS THE FOCUSED BUS.",
        "LEFT/RIGHT ADJUSTS THE FOCUSED BUS.",
        "←/→ РЕГУЛИРУЕТ ВЫБРАННУЮ ШИНУ.",
    ),
    (
        "KEY REMAPPING IS NOT EDITABLE YET.",
        "KEY REMAPPING IS NOT EDITABLE YET.",
        "ПЕРЕНАЗНАЧЕНИЕ КЛАВИШ ПОКА НЕ РЕДАКТИРУЕТСЯ.",
    ),
    (
        "[←→] ADJUST    [ENTER] SELECT    [ESC] BACK",
        "[←→] ADJUST    [ENTER] SELECT    [ESC] BACK",
        "[←→] ИЗМЕНИТЬ    [ENTER] ВЫБРАТЬ    [ESC] НАЗАД",
    ),
    // Audio buses.
    ("MASTER", "MASTER", "ОБЩАЯ"),
    ("UI", "UI", "ИНТЕРФЕЙС"),
    ("MUSIC", "MUSIC", "МУЗЫКА"),
    ("AMBIENCE", "AMBIENCE", "АТМОСФЕРА"),
    ("SFX", "SFX", "ЭФФЕКТЫ"),
    ("ENGINE", "ENGINE", "ДВИГАТЕЛЬ"),
    ("WATER", "WATER", "ВОДА"),
    ("WEAPONS", "WEAPONS", "ОРУЖИЕ"),
    ("VOICE", "VOICE", "ГОЛОС"),
    ("CHAT", "CHAT", "ЧАТ"),
    // Controls rows.
    ("MOVE", "MOVE", "ДВИЖЕНИЕ"),
    ("LOOK", "LOOK", "ОБЗОР"),
    ("FIRE", "FIRE", "ОГОНЬ"),
    ("RELOAD", "RELOAD", "ПЕРЕЗАРЯДКА"),
    ("AMMO", "AMMO", "БОЕПРИПАС"),
    ("PUMP", "PUMP", "НАСОС"),
    ("EXTINGUISH", "EXTINGUISH", "ТУШЕНИЕ"),
    ("BULKHEAD", "BULKHEAD", "ПЕРЕБОРКА"),
    ("REPAIR", "REPAIR", "РЕМОНТ"),
    ("STATION", "STATION", "ПОСТ"),
    ("CHAT / STATIONS", "CHAT / STATIONS", "ЧАТ / ПОСТЫ"),
    ("MAP", "MAP", "КАРТА"),
    ("PAUSE", "PAUSE", "ПАУЗА"),
    // Keyed entries: templates and names a `format!` would otherwise leave
    // untranslated.
    ("settings.theme", "THEME: {theme}", "ТЕМА: {theme}"),
    ("theme.amber", "AMBER", "ЯНТАРНАЯ"),
    ("theme.nvidia", "NVIDIA", "NVIDIA"),
    (
        "settings.language",
        "LANGUAGE: {language}",
        "ЯЗЫК: {language}",
    ),
    ("settings.compass", "COMPASS: {edge}", "КОМПАС: {edge}"),
    ("edge.top", "TOP", "СВЕРХУ"),
    ("edge.bottom", "BOTTOM", "СНИЗУ"),
    // Main menu, pause and loading chrome.
    (
        "[^v] NAVIGATE    [ENTER] SELECT    [ESC] BACK",
        "[^v] NAVIGATE    [ENTER] SELECT    [ESC] BACK",
        "[^v] НАВИГАЦИЯ    [ENTER] ВЫБОР    [ESC] НАЗАД",
    ),
    ("NAVAL COMBAT", "NAVAL COMBAT", "МОРСКОЙ БОЙ"),
    ("RFS CLIENT", "RFS CLIENT", "КЛИЕНТ RFS"),
    ("[ESC] RESUME", "[ESC] RESUME", "[ESC] ПРОДОЛЖИТЬ"),
    (
        "EXIT TO DESKTOP",
        "EXIT TO DESKTOP",
        "ВЫХОД НА РАБОЧИЙ СТОЛ",
    ),
    ("PAUSED", "PAUSED", "ПАУЗА"),
    ("SESSION PAUSED", "SESSION PAUSED", "СЕССИЯ НА ПАУЗЕ"),
    ("CONNECTING", "CONNECTING", "ПОДКЛЮЧЕНИЕ"),
    ("CANCEL   [ESC]", "CANCEL   [ESC]", "ОТМЕНА   [ESC]"),
    (
        "CONTACTING SERVER...",
        "CONTACTING SERVER...",
        "СВЯЗЬ С СЕРВЕРОМ...",
    ),
    (
        "CONTACTING SERVER... WAITING FOR THE WORLD SNAPSHOT TO ARRIVE OVER THE WIRE",
        "CONTACTING SERVER... WAITING FOR THE WORLD SNAPSHOT TO ARRIVE OVER THE WIRE",
        "СВЯЗЬ С СЕРВЕРОМ... ЖДЁМ СНИМОК МИРА ПО СЕТИ",
    ),
    (
        "check that the server is running",
        "check that the server is running",
        "проверьте, что сервер запущен",
    ),
    ("TIP", "TIP", "СОВЕТ"),
    // Connection failure and loss.
    (
        "CONNECTION FAILED",
        "CONNECTION FAILED",
        "ПОДКЛЮЧЕНИЕ НЕ УДАЛОСЬ",
    ),
    ("CONNECTION LOST", "CONNECTION LOST", "СВЯЗЬ ПОТЕРЯНА"),
    (
        "RETURN TO SERVER BROWSER",
        "RETURN TO SERVER BROWSER",
        "ВЕРНУТЬСЯ К СПИСКУ СЕРВЕРОВ",
    ),
    (
        "CHECK THAT THE SERVER IS RUNNING AND TRY AGAIN.",
        "CHECK THAT THE SERVER IS RUNNING AND TRY AGAIN.",
        "ПРОВЕРЬТЕ, ЧТО СЕРВЕР ЗАПУЩЕН, И ПОПРОБУЙТЕ СНОВА.",
    ),
    (
        "THE LINK TO THE SERVER WAS LOST. RETURN TO THE BROWSER TO RECONNECT.",
        "THE LINK TO THE SERVER WAS LOST. RETURN TO THE BROWSER TO RECONNECT.",
        "СВЯЗЬ С СЕРВЕРОМ ПОТЕРЯНА. ВЕРНИТЕСЬ К СПИСКУ, ЧТОБЫ ПЕРЕПОДКЛЮЧИТЬСЯ.",
    ),
    // Server browser.
    ("FAVORITES", "FAVORITES", "ИЗБРАННОЕ"),
    ("HISTORY", "HISTORY", "ИСТОРИЯ"),
    ("INTERNET", "INTERNET", "ИНТЕРНЕТ"),
    ("LOCAL", "LOCAL", "ЛОКАЛЬНЫЕ"),
    ("JOIN SERVER", "JOIN SERVER", "ВОЙТИ НА СЕРВЕР"),
    (
        "JOIN A SERVER AND IT WILL SHOW UP HERE.",
        "JOIN A SERVER AND IT WILL SHOW UP HERE.",
        "ПОДКЛЮЧИТЕСЬ К СЕРВЕРУ, И ОН ПОЯВИТСЯ ЗДЕСЬ.",
    ),
    (
        "NO FAVORITE SERVERS",
        "NO FAVORITE SERVERS",
        "НЕТ ИЗБРАННЫХ СЕРВЕРОВ",
    ),
    (
        "NO RECENT SESSIONS",
        "NO RECENT SESSIONS",
        "НЕТ НЕДАВНИХ СЕССИЙ",
    ),
    (
        "NO SERVER SELECTED",
        "NO SERVER SELECTED",
        "СЕРВЕР НЕ ВЫБРАН",
    ),
    (
        "NO SERVERS CONFIGURED",
        "NO SERVERS CONFIGURED",
        "СЕРВЕРЫ НЕ НАСТРОЕНЫ",
    ),
    ("no servers", "no servers", "НЕТ СЕРВЕРОВ"),
    (
        "Nothing to join",
        "Nothing to join",
        "НЕ К ЧЕМУ ПОДКЛЮЧАТЬСЯ",
    ),
    ("PIN FAVORITE", "PIN FAVORITE", "В ИЗБРАННОЕ"),
    ("UNPIN FAVORITE", "UNPIN FAVORITE", "УБРАТЬ ИЗ ИЗБРАННОГО"),
    (
        "PIN A SERVER WITH THE BUTTON IN ITS DETAILS.",
        "PIN A SERVER WITH THE BUTTON IN ITS DETAILS.",
        "ЗАКРЕПИТЕ СЕРВЕР КНОПКОЙ В ЕГО ДЕТАЛЯХ.",
    ),
    ("PING", "PING", "ПИНГ"),
    ("OFFLINE", "OFFLINE", "НЕ В СЕТИ"),
    ("PLAYERS", "PLAYERS", "ИГРОКИ"),
    ("REFRESH", "REFRESH", "ОБНОВИТЬ"),
    ("ROWS", "ROWS", "СТРОКИ"),
    ("SERVER BROWSER", "SERVER BROWSER", "СПИСОК СЕРВЕРОВ"),
    ("SERVER NAME", "SERVER NAME", "ИМЯ СЕРВЕРА"),
    (
        "SET RFS_SERVER OR START THE LOCAL SERVER, THEN REFRESH.",
        "SET RFS_SERVER OR START THE LOCAL SERVER, THEN REFRESH.",
        "ЗАДАЙТЕ RFS_SERVER ИЛИ ЗАПУСТИТЕ ЛОКАЛЬНЫЙ СЕРВЕР, ЗАТЕМ ОБНОВИТЕ.",
    ),
    ("MODE", "MODE", "РЕЖИМ"),
    (
        "NAVAL DOMINATION",
        "NAVAL DOMINATION",
        "МОРСКОЕ ДОМИНИРОВАНИЕ",
    ),
    ("OPEN SEA", "OPEN SEA", "ОТКРЫТОЕ МОРЕ"),
    (
        "RFS DEDICATED SERVER",
        "RFS DEDICATED SERVER",
        "ВЫДЕЛЕННЫЙ СЕРВЕР RFS",
    ),
    // HUD.
    ("HP", "HP", "КОРПУС"),
    ("SPD", "SPD", "ХОД"),
    ("FUEL", "FUEL", "ТОПЛИВО"),
    ("COOL", "COOL", "ОТКАТ"),
    ("CAPTAIN", "CAPTAIN", "КАПИТАН"),
    (
        "Complete the objective",
        "Complete the objective",
        "ВЫПОЛНИТЕ ЗАДАЧУ",
    ),
    (
        "NO STATIONS IN VIEW",
        "NO STATIONS IN VIEW",
        "ПОСТОВ В ПОЛЕ ЗРЕНИЯ НЕТ",
    ),
    // Loading tips.
    (
        "A damaged hull turns slower. Protect your engines.",
        "A damaged hull turns slower. Protect your engines.",
        "ПОВРЕЖДЁННЫЙ КОРПУС ПОВОРАЧИВАЕТ МЕДЛЕННЕЕ. БЕРЕГИТЕ ДВИГАТЕЛИ.",
    ),
    (
        "Check your target before you fire. Friendly hulls burn the same.",
        "Check your target before you fire. Friendly hulls burn the same.",
        "ПРОВЕРЯЙТЕ ЦЕЛЬ ПЕРЕД ВЫСТРЕЛОМ. СВОИ ГОРЯТ ТАК ЖЕ.",
    ),
    (
        "Keep an eye on the wind: it changes how your shells fall.",
        "Keep an eye on the wind: it changes how your shells fall.",
        "СЛЕДИТЕ ЗА ВЕТРОМ: ОН МЕНЯЕТ ПАДЕНИЕ СНАРЯДОВ.",
    ),
    (
        "Press Escape in battle to open the pause menu.",
        "Press Escape in battle to open the pause menu.",
        "НАЖМИТЕ ESC В БОЮ, ЧТОБЫ ОТКРЫТЬ МЕНЮ ПАУЗЫ.",
    ),
    (
        "Reloading while turning keeps you in the fight.",
        "Reloading while turning keeps you in the fight.",
        "ПЕРЕЗАРЯДКА НА ЦИРКУЛЯЦИИ ДЕРЖИТ ВАС В БОЮ.",
    ),
    (
        "Ships flooded at the bow lose speed first.",
        "Ships flooded at the bow lose speed first.",
        "ЗАТОПЛЕННЫЙ НОС СНАЧАЛА СНИМАЕТ ХОД.",
    ),
    (
        "The sea state affects both aim and speed.",
        "The sea state affects both aim and speed.",
        "СОСТОЯНИЕ МОРЯ ВЛИЯЕТ И НА ПРИЦЕЛ, И НА ХОД.",
    ),
    (
        "Watch the horizon: low targets can vanish behind the swell.",
        "Watch the horizon: low targets can vanish behind the swell.",
        "СЛЕДИТЕ ЗА ГОРИЗОНТОМ: НИЗКИЕ ЦЕЛИ ПРОПАДАЮТ ЗА ВОЛНОЙ.",
    ),
    // Controls and the legacy menu labels.
    ("ARROWS / MOUSE", "ARROWS / MOUSE", "СТРЕЛКИ / МЫШЬ"),
    ("Main Menu", "Main Menu", "ГЛАВНОЕ МЕНЮ"),
    ("Single Player", "Single Player", "ОДИНОЧНАЯ ИГРА"),
    ("Ship Selection", "Ship Selection", "ВЫБОР КОРАБЛЯ"),
    ("Loadout Selection", "Loadout Selection", "ВЫБОР СНАРЯЖЕНИЯ"),
    ("Primary Weapon", "Primary Weapon", "ОСНОВНОЕ ОРУЖИЕ"),
    (
        "Secondary Weapon",
        "Secondary Weapon",
        "ВСПОМОГАТЕЛЬНОЕ ОРУЖИЕ",
    ),
    ("Quit to Menu", "Quit to Menu", "ВЫЙТИ В МЕНЮ"),
    ("Quit Game", "Quit Game", "ВЫЙТИ ИЗ ИГРЫ"),
];

/// The entry for a key or an English source text.
fn entry(text: &str) -> Option<&'static Entry> {
    ENTRIES
        .iter()
        .find(|(key, en, _)| *key == text || *en == text)
}

/// The interface dictionary: English source text (or key) → Russian.
///
/// Only whole static strings are translated. Dynamic text (a percentage, a
/// server's name, a player's chat line) passes through unchanged, which is
/// what keeps the dictionary safe: an unknown string is never mangled.
pub fn translate(locale: Locale, text: &str) -> &str {
    match entry(text) {
        // An untranslated entry falls back to English rather than showing an
        // empty label.
        Some((_, en, "")) => en,
        Some((_, en, ru)) => {
            if locale == Locale::English {
                en
            } else {
                ru
            }
        }
        None => text,
    }
}

/// Translate a key, as a `'static` string.
///
/// `tr(English, key)` is the English source; an unknown key is returned as
/// itself, which keeps a typo visible instead of blanking the row.
pub fn tr(locale: Locale, key: &'static str) -> &'static str {
    match entry(key) {
        Some((_, en, "")) if locale == Locale::Russian => en,
        Some((_, en, ru)) => {
            if locale == Locale::English {
                en
            } else {
                ru
            }
        }
        None => key,
    }
}

/// Translate a key and fill `{name}` placeholders from `args`.
///
/// Unknown placeholders are left untouched: a template edited to mention a
/// value the caller does not pass shows `{value}` rather than losing the word.
pub fn tr_args(locale: Locale, key: &'static str, args: &[(&str, &str)]) -> String {
    let mut text = tr(locale, key).to_string();
    for (name, value) in args {
        text = text.replace(&format!("{{{name}}}"), value);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_migrated_string_still_translates() {
        // The old table's pairs, spot-checked by category plus a full walk:
        // every entry with a Russian line must return it, and every English
        // source must still be found by `translate`.
        for (key, en, ru) in ENTRIES {
            assert_eq!(translate(Locale::English, key), *en, "key {key}");
            if !ru.is_empty() {
                assert_eq!(translate(Locale::Russian, key), *ru, "key {key}");
                assert_eq!(translate(Locale::Russian, en), *ru, "source {en}");
            }
        }
        assert_eq!(translate(Locale::Russian, "SETTINGS"), "НАСТРОЙКИ");
        assert_eq!(translate(Locale::Russian, "PLAY"), "ИГРАТЬ");
        assert_eq!(
            translate(
                Locale::Russian,
                "[←→] ADJUST    [ENTER] SELECT    [ESC] BACK"
            ),
            "[←→] ИЗМЕНИТЬ    [ENTER] ВЫБРАТЬ    [ESC] НАЗАД"
        );
        assert_eq!(translate(Locale::Russian, "MASTER"), "ОБЩАЯ");
    }

    #[test]
    fn an_unknown_string_passes_through_unchanged() {
        assert_eq!(
            translate(Locale::Russian, "127.0.0.1:7777"),
            "127.0.0.1:7777"
        );
        assert_eq!(translate(Locale::Russian, "42%"), "42%");
        assert_eq!(tr(Locale::Russian, "no.such.key"), "no.such.key");
    }

    #[test]
    fn english_is_the_fallback_for_a_missing_translation() {
        // Every entry is reachable in English even when Russian is empty.
        for (key, en, _) in ENTRIES {
            assert_eq!(tr(Locale::English, key), *en);
        }
    }

    #[test]
    fn placeholders_are_interpolated_per_locale() {
        assert_eq!(
            tr_args(Locale::English, "settings.theme", &[("theme", "AMBER")]),
            "THEME: AMBER"
        );
        assert_eq!(
            tr_args(Locale::Russian, "settings.theme", &[("theme", "ЯНТАРНАЯ")]),
            "ТЕМА: ЯНТАРНАЯ"
        );
        // A placeholder the caller did not pass stays visible.
        assert_eq!(
            tr_args(Locale::English, "settings.theme", &[]),
            "THEME: {theme}"
        );
    }

    #[test]
    fn a_key_and_its_english_source_are_the_same_entry() {
        assert_eq!(
            translate(Locale::Russian, "settings.theme"),
            "ТЕМА: {theme}"
        );
        assert_eq!(
            translate(Locale::Russian, "THEME: {theme}"),
            "ТЕМА: {theme}"
        );
    }

    /// Completeness is a property, not a one-time cleanup: a new entry with an
    /// empty Russian line would silently fall back to English.
    #[test]
    fn no_entry_is_left_untranslated() {
        let missing: Vec<&str> = ENTRIES
            .iter()
            .filter(|(_, _, ru)| ru.is_empty())
            .map(|(key, _, _)| *key)
            .collect();
        assert!(missing.is_empty(), "untranslated entries: {missing:?}");
    }

    /// `entry()` matches by key OR English source and stops at the first hit:
    /// a name used twice would silently shadow the later entry.
    #[test]
    fn every_dictionary_name_is_unique() {
        let mut seen = std::collections::HashSet::new();
        for (key, en, _) in ENTRIES {
            let names: &[&str] = if key == en {
                &[*key][..]
            } else {
                &[*key, *en][..]
            };
            for name in names {
                assert!(seen.insert(*name), "duplicate dictionary name: {name}");
            }
        }
    }
}
