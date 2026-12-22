# RFS Naval Combat 0.4.0

Морская боевая игра на Rust: клиент с собственным RHI-рендером на Vulkan и
авторитетный выделенный сервер. Статус — **альфа**.

Полное описание, ограничения и переменные окружения: [`.DOC/README.md`](.DOC/README.md).

## Структура

| Часть | Где | Что |
|---|---|---|
| Клиент | корень (`Cargo.toml`), `src/` | окно, меню, HUD, рендер, звук, сетевой мост |
| RHI | `src/rhi` | собственный слой графических API (живой бэкенд — Vulkan, Windows) |
| Сервер | `server_src/` | 7 крейтов: `core`, `net`, `sim`, `ship`, `damage`, `server`, `stress` |
| Инструменты | `Tool/` | `harness`, `client_tests`, `wireaudit` |
| Эксплуатация | `ops/orchestrator` | Go-супервизор серверов |

## Сборка и запуск

```bat
build_all.bat
```

Отдельно: `cargo build --workspace` в корне, `server_src`, `Tool`;
`go build ./...` в `ops/orchestrator`.

```bat
cargo run --bin rfs-client        :: клиент (из корня)
cargo run -- --ships 15          :: сервер (из server_src)
```

Клиент по умолчанию подключается к `127.0.0.1:7777` после меню (Play → Join).
Требования: Windows, Rust stable, рабочий Vulkan-драйвер; Go 1.23+ для супервизора.

## Тесты

```bat
run_all_tests.bat
```

Покрывает три Rust-воркспейса, Go-супервизор, `fmt` и `clippy -D warnings`.
GPU-тесты живут в `Tool/client_tests` и требуют реального адаптера (в CI не идут).

## Документация

- [`.DOC/README.md`](.DOC/README.md) — обзор проекта и известные ограничения.
- [`.DOC/BUGS.md`](.DOC/BUGS.md) — реестр дефектов.
- [`.DOC/На будущие планы/TODO.md`](<.DOC/На будущие планы/TODO.md>) — план работ.
- [`.DOC/AGENTS.md`](.DOC/AGENTS.md) — правила работы над репозиторием.
- [`server_src/README.md`](server_src/README.md) — сервер, аутентификация, control-канал.

## Лицензия

Proprietary. Все права у RFS Team и NAREZKA578.
