![Smelter — литейный цех и раскалённый куб на конвейере](docs/assets/smelter.png)

[![Windows и Linux](https://github.com/hutler/UmpaLumpaCDCI/actions/workflows/ci.yml/badge.svg)](https://github.com/hutler/UmpaLumpaCDCI/actions/workflows/ci.yml)
[![Выпуск](https://img.shields.io/github/v/release/hutler/UmpaLumpaCDCI?label=release&color=087d80)](https://github.com/hutler/UmpaLumpaCDCI/releases/latest)
[![MIT](https://img.shields.io/badge/license-MIT-385365)](LICENSE)

**Smelter** — самостоятельный сервер CI/CD для игровых команд. Он собирает код и игровые ресурсы из Git и Lode, запускает тесты на ваших машинах и выдаёт проверенный пакет тестировщикам. Для каждого запуска сохраняются точные ревизии, команды, журналы и хеши файлов.

**[Скачать для Windows и Linux x64](https://github.com/hutler/UmpaLumpaCDCI/releases/latest)** · [Руководство пользователя](docs/user-guide.md) · [Интеграция с Lode](docs/lode.md) · [Сборка из исходников](#сборка)

В 1.4.0 доступен [пилот PSina](docs/integrations/psina.md) для проверки прав и доступа к конкретной попытке сборки. Подключайте только отдельную копию. В управляемом режиме задания остаются в очереди без исполнения.

В Smelter 1.4.0 можно [подключить UBA к C++ сборке Unreal на Win64](docs/uba.md).
Локальный профиль работает без Horde. Для распределённой компиляции нужен отдельный пул Horde.
До первой отправки задания с ускорителем [сохраните резервную копию для отката](docs/uba.md#отключение-и-откат).

Для развёртывания через ИИ-агента откройте [инструкцию для ИИ-агента](docs/agents/AGENTS.md). В распакованном выпуске 1.4.0 она находится в корне под именем `AGENTS.md`. Начните с определения прав и состояния существующей установки.

## От коммита до QA

| Задача | Как это работает |
|---|---|
| Собрать игру | [YAML](docs/pipelines.md) связывает шаги и передаёт артефакты. Агент подбирается по ОС, SDK, GPU и меткам. |
| Совместить код и контент | Для [Git и Lode](docs/lode.md) фиксируются SHA коммита и ревизия депо. Повтор использует сохранённый план. |
| Проверить изменение до интеграции | [Отдельный агент](docs/sources.md#выделенный-агент-для-проверок) запускает PR или shelf в контейнере. [Статус](docs/checks.md) относится к конкретному изменению. |
| Разобрать сбой | [Диагностика](docs/diagnostics.md) связывает сообщение компилятора со строкой журнала. [Игровые отчёты](docs/game-reports.md) показывают тесты, кадры и показатели производительности. |
| Передать сборку | В [Channels](docs/channels.md) издатель назначает пакет в QA. Тестировщики скачивают его без пересборки. |

## Первый запуск на одной машине

Для постоянной установки начните с [проверки подписи и установки](docs/install.md). Для пробного запуска распакуйте ZIP из [проверенного выпуска](https://github.com/hutler/UmpaLumpaCDCI/releases/latest) в новый закрытый каталог. Откройте в нём три окна PowerShell 7 под обычной учётной записью. Пример использует Windows и не требует Node.js.

**1. Сервер.** Выполните `init` один раз. В дальнейшем достаточно `serve`.

```powershell
.\smelter.exe init
if ($LASTEXITCODE) { throw 'init' }
.\smelter.exe doctor
if ($LASTEXITCODE) { throw 'doctor' }
.\smelter.exe serve
```

**2. Исполнитель.** Дождитесь запуска сервера. Для первой регистрации нужен одноразовый токен.

```powershell
.\smelter.exe --role admin token --out .smelter/enroll.token
if ($LASTEXITCODE) { throw 'token' }
.\smelter-agent.exe --ca .smelter/cert.pem --token-file .smelter/enroll.token
```

**3. Первая команда.** После подключения агента узнайте, под какой учётной записью он выполняет задания.

```powershell
$run = .\smelter.exe --role admin --json run -- whoami.exe | ConvertFrom-Json
if ($LASTEXITCODE) { throw 'run' }
.\smelter.exe --role reader wait $run.run_id --timeout-secs 120
if ($LASTEXITCODE) { throw "inspect run $($run.run_id)" }
.\smelter.exe --role reader logs $run.run_id
.\smelter.exe --role reader status $run.run_id
```

Ожидайте имя пользователя и статус `succeeded`. Откройте [Runs](https://localhost:7443/), сверьте сертификат с `.smelter/cert.pem` и войдите с токеном из `.smelter/reader.token`. [Дальше соберите первый артефакт](docs/user-guide.md#первый-пайплайн).

> Обычный агент выполняет доверенные команды с правами своей учётной записи. Храните `admin.token` на сервере. Для PR и shelves используйте выделенный Linux-хост с Docker. Секреты в командах, журналах и артефактах увидят читатели.

## Сборка

Нужны Rust stable с поддержкой edition 2024, Node.js 24+, npm и компилятор C. Для Windows установите Visual Studio Build Tools с C++ и Windows SDK. Запускайте из корня репозитория.

```sh
npm --prefix web ci
npm --prefix web run build
cargo build --locked --workspace --release
```

В `target/release` появятся сервер с CLI `smelter`, агент `smelter-agent`, игровой инструмент `smelter-game` и установщик `smelter-setup`. Сборка из исходников создаёт исполняемые файлы без подписанного манифеста. Для пробного запуска перейдите в каталог бинарников. На Linux запускайте `./smelter` и `./smelter-agent` без расширения, для первой команды укажите `whoami`.

## Документация

- **Пользователю** — [первый запуск и ежедневная работа](docs/user-guide.md), [веб-интерфейс](docs/team.md), [пайплайны](docs/pipelines.md), [примеры](examples/).
- **Автору расширений** — [установка и ограничения](docs/extensions/README.md), [SDK и примеры JavaScript](sdk/README.md), [совместимость с 1.1.1](docs/extensions/compatibility.md). Профили экспериментальные.
- **Пилот PSina в 1.4.0** — [границы режима и возврат](docs/integrations/psina.md), [профиль и ссылки на сборки](docs/integrations/README.md).
- **Интегратору** — [Lode](docs/lode.md), [источники и изоляция](docs/sources.md), [вебхуки и расписания](docs/events.md), [права, CLI и MCP](docs/automation.md), [необязательная модель](docs/ai.md).
- **Игровой команде** — [тестовая сцена Tide](docs/game-testing.md), [запуск игры](docs/game-runner.md), [каналы QA](docs/channels.md), [SteamPipe](docs/steam.md), [доставка в Steam и папки](docs/deploy.md). Отправка в закрытую ветку `qa` выключена до настройки. Проверена локально, живая приёмка Steamworks остаётся открытой.
- **Администратору** — [установка, обновление и откат](docs/install.md), [переход со старых версий](docs/user-guide.md#обновление), [резервные копии и восстановление](docs/operations.md).
- **Разработчику** — [сборка и тесты](docs/development.md), [приёмка](docs/acceptance.md), [нагрузка](docs/performance.md), [задержки журналов на Windows Server](docs/log-latency.md).

Перед переходом на 1.4.0 ознакомьтесь с [ограничениями отката M8](docs/extensions/compatibility.md). При обновлении с 1.1.0 [сохраните реестр расширений 1.1.0](docs/extensions/README.md#переход-с-110) на каждом узле до первого изменения. Перед первым использованием расширений сохраните резервную копию данных сервера. Для возврата к 1.0.6 после создания планов с расширениями потребуется эта копия. [Инструкция по обновлению](docs/user-guide.md#обновление).

Проверяйте настройки издателя через `deploy check`, а результаты каждого получателя — в **Channels → QA → Deployment history**. После восстановления сервера отправку нужно подтвердить заново. Для неизвестного результата сначала нужна сверка. [Настройка и обновление с 1.0.5](docs/deploy.md). Протокол агента сохранён. После первого задания с ускорителем сервер использует схему SQLite 10.

[MIT](LICENSE) © 2026 hutler.
