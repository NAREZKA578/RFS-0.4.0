# Скриншоты интерфейса

Сняты с живого клиента `rfs-client` (Vulkan, 1600×900, если не оговорено иное).
Каждый кадр сделан через штатный диагностический дамп
`RFS_DUMP_PRESENTED` на конкретном кадре, а экран в момент съёмки подтверждён
строкой `screen ...` в логе клиента.

| Файл | Экран |
|---|---|
| `menu_main.png` | Главное меню |
| `menu_main_resized.png` | Главное меню в уменьшенном окне (ресайз во время работы) |
| `menu_browser.png` | Браузер серверов, вкладка INTERNET |
| `menu_browser_resized.png` | Браузер серверов в уменьшенном окне |
| `menu_favorites.png` | Браузер серверов, вкладка FAVORITES (сервер закреплён) |
| `menu_history.png` | Браузер серверов, вкладка HISTORY (пустая) |
| `menu_settings_gameplay.png` | Настройки → GAMEPLAY |
| `menu_settings_audio.png` | Настройки → AUDIO |
| `menu_settings_video.png` | Настройки → VIDEO |
| `menu_settings_controls.png` | Настройки → CONTROLS |
| `menu_settings_russian.png` | Настройки → GAMEPLAY с переключённым языком (RU) |
| `menu_loading.png` | Экран загрузки/подключения |
| `menu_failed.png` | Диалог «соединение не удалось» |
| `game_hud.png` | В игре: HUD поверх мира |
| `game_pause.png` | Пауза |
| `game_chat.png` | Игровой чат с набранной строкой |
| `game_picker.png` | Список постов (station picker) |

Игровые кадры сняты с локальным сервером (`server_src/target/debug/server.exe`)
и автоподключением клиента (`RFS_AUTOPLAY=1`).

Анализ интерфейса и список исправлений — в `UI-ANALYSIS.md` рядом.
