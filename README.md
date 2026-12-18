# Smelter

[![Windows and Linux](https://github.com/hutler/UmpaLumpaCDCI/actions/workflows/ci.yml/badge.svg)](https://github.com/hutler/UmpaLumpaCDCI/actions/workflows/ci.yml)

Smelter запускает команды сборки на отдельной машине и сохраняет их вывод.
В M4 работают сервер с CLI (`smelter`), исполнитель (`smelter-agent`),
программа запуска игровых тестов (`smelter-game`) и встроенная
страница с историей запусков. Сервер хранит состояния в SQLite в режиме WAL и пишет
логи на диск. Исполнитель сам устанавливает исходящее соединение по HTTPS и WSS.

[Пайплайны](docs/pipelines.md) поддерживают Git и Lode по отдельности и вместе, фиксируют
ревизии на весь запуск, передают файлы между исполнителями с проверкой SHA-256
и предоставляют результаты через MCP. [Пример без VCS](examples/smelter.yml)
можно запустить сразу после подключения исполнителя с Node.js.

Для [игровых сборок](docs/game-testing.md) доступны таймауты, сбор дампов,
JUnit и сравнение кадров, размера пакета и времени рендера. Отчёт привязан
к попытке и SHA-256 пакета. В браузере откройте запуск и передвиньте разделитель,
чтобы сравнить изображения. См. [настройку запуска](docs/game-runner.md) и
[JSON Lines для своего движка](docs/game-reports.md).

[Диагностика](docs/diagnostics.md) группирует сообщения компилятора,
открывает соответствующие строки лога и сравнивает результат с последней
успешной сборкой. [Внешним агентам](docs/automation.md) можно разрешить запуск
заранее зарегистрированных проектов через MCP. Для чтения достаточно роли
`reader`. Для запуска без публикации используйте `operator`.

[Подключение модели](docs/ai.md) необязательно. Веб-интерфейс отделяет
гипотезы от фактов. Администратор может сравнить исходный YAML с предложенной
заменой заданий и отклонить её. Сохранение требует явного подтверждения.

Для проверки изменений до интеграции настройте [источники и изолированный
исполнитель](docs/sources.md), [запуск по событиям](docs/events.md) и
[статусы GitHub PR и Lode Checks](docs/checks.md). Пример привязки к последней
успешной сборке движка приведён в [руководстве по пайплайнам](docs/pipelines.md#выбор-движка).

**Обычный исполнитель запускает доверенные команды с правами своей учётной записи.**
Ограничьте доступ к `admin.token`. Для PR и shelves требуется отдельный исполнитель
с локальным Docker и заранее загруженным образом. Без него такие задания остаются
в очереди. Любой, кто читает историю, видит команды, параметры,
адреса источников, файлы и логи. Не передавайте секреты через YAML.

## Сборка

Нужны Rust stable с поддержкой edition 2024, Node.js 24 или новее с npm и компилятор C.
На Windows установите Visual Studio Build Tools с компонентами C++ и Windows SDK.
Для тестового проекта нужен CMake 3.16+. На Windows тесты также ищут его через
`vswhere` в составе Visual Studio.

Из корня репозитория выполните команды по порядку. Статика Svelte встраивается
в сервер при компиляции. После изменения UI заново соберите и интерфейс, и сервер.

```sh
npm --prefix web ci
npm --prefix web run build
cargo build --locked --workspace
```

Бинарники находятся в `target/debug/`. Чтобы собрать оптимизированную версию,
добавьте `--release` к команде Cargo и используйте `target/release/`.
Для работы самих бинарников Node.js не нужен. Он понадобится для примеров и тестов.

**Обновление с M0–M3.** Дождитесь завершения заданий, остановите процессы и сохраните
копию всего каталога данных сервера. Если до M3 для внешних интеграций использовались
имена `operator.token`, `publisher.token` или `ai.token` в этом каталоге,
переименуйте эти файлы и обновите пути в настройках интеграций до запуска M4.
Обновите сервер и исполнителей. Для игровых тестов добавьте `smelter-game`
в PATH исполнителя или укажите полный путь к нему. Первый запуск `serve`
обновит SQLite и создаст недостающие `reader.token`, `operator.token` и
`publisher.token`. Повторная инициализация не нужна.
Для отката используйте сохранённую копию. Исполнители M1 не получают задания с опциями M2.

## Первый запуск на одной машине

Пример для PowerShell 7. Откройте три терминала в корне проекта.
На Linux те же команды Smelter доступны как `./target/debug/smelter`
и `./target/debug/smelter-agent`.

**1. Сервер.** Инициализацию выполняйте один раз. По умолчанию сервер слушает
`127.0.0.1:7443`.

```powershell
./target/debug/smelter init
./target/debug/smelter serve
```

**2. Исполнитель.** Выпустите одноразовый токен сроком на 10 минут и передайте его
через файл. При последующих стартах пропускайте команду `token` и аргумент
`--token-file`. Сохранённая регистрация находится в `.smelter-agent/agent.json`.

```powershell
./target/debug/smelter token --out .smelter/enroll.token
./target/debug/smelter-agent --ca .smelter/cert.pem --token-file .smelter/enroll.token
```

**3. Клиент.** Поставьте в очередь одну команду и прочитайте результат.

```powershell
$smelter = './target/debug/smelter'
$node = (Get-Command node).Source
$run = & $smelter --json run -- $node --version | ConvertFrom-Json
& $smelter logs $run.run_id --follow
& $smelter status $run.run_id
& $smelter list
```

Команда `run` возвращает идентификатор сразу после постановки в очередь.
Для автоматизации используйте `--json status` и поля `status`, `exit_code`, `reason`.
Аргументы после `--` передаются исполняемому файлу без оболочки. Рабочий каталог
создаётся на машине исполнителя для каждой попытки заново. Путь к файлам проекта
должен быть доступен именно на ней.

Откройте [страницу запусков](https://localhost:7443/). Для локальной установки
сервер генерирует самоподписанный сертификат. Проверьте его соответствие
`.smelter/cert.pem` перед вводом токена из `.smelter/admin.token`.
Не передавайте ключ администратора в URL, аргументах команд сборки или логах.

### Сборка CMake, ошибка и отмена

В третьем терминале выполните команды ниже. Режим `build` компилирует и запускает
небольшую программу на C, `fail` возвращает код 17, а `tree` создаёт дочерний процесс.

```powershell
$probe = (Resolve-Path tests/fixtures/probe.mjs).Path
$build = & $smelter --json run -- $node $probe build | ConvertFrom-Json
& $smelter logs $build.run_id --follow
& $smelter status $build.run_id

$fail = & $smelter --json run -- $node $probe fail | ConvertFrom-Json
& $smelter logs $fail.run_id --follow
& $smelter status $fail.run_id

$tree = & $smelter --json run -- $node $probe tree | ConvertFrom-Json
& $smelter logs $tree.run_id
```

Когда в логе появятся `PARENT_PID` и `CHILD_PID`, отмените запуск.

```powershell
& $smelter cancel $tree.run_id
& $smelter logs $tree.run_id --follow
& $smelter status $tree.run_id
```

Остановите сервер через Ctrl+C и снова выполните `./target/debug/smelter serve`.
Команда `list` покажет сохранённые результаты. При обрыве связи активная попытка
переходит в `lost`. Ручная команда не повторяется автоматически. В YAML разрешён
один повтор безопасного шага при потере агента. Задания в очереди продолжают ждать
свободного исполнителя.

## Отдельная машина в локальной сети

При первой инициализации задайте имя или IP из локальной сети через
`smelter init --host ci.example.test`. Укажите адрес интерфейса сервера через
`smelter serve --listen 192.0.2.10:7443`. Замените примеры на свои значения.
Если слушатель больше не доступен через localhost, клиенту также нужен
`--server https://ci.example.test:7443`.

Передайте на машину исполнителя по доверенному каналу только `cert.pem`
и созданный командой `token --out` одноразовый токен. Укажите исполнителю
`--server https://ci.example.test:7443 --ca cert.pem --token-file enroll.token`.
После регистрации удалите использованный файл токена. Храните `key.pem` только
на сервере. Ограничьте доступ к обоим каталогам данных средствами ОС.
У сервера и исполнителя есть независимые параметры `--data-dir`.

## Проверки

После сборки выполните команды из корня проекта.

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
npm --prefix web run check
npm --prefix web test
node tests/fixtures/check.mjs
node tests/e2e.mjs
node tests/recovery.mjs
node tests/scheduler.mjs
node tests/artifacts.mjs
node tests/m1.mjs
node tests/m3.mjs
node tests/m4.mjs
```

Для M4 нужен также компилятор C++17. В [инструкции по тестам](docs/game-testing.md)
описаны отдельные прогоны на GPU и с установленным Unreal Engine.

Для Git-сценария нужен Git CLI. Проверка M3 также требует CMake и компилятор C.
Она воспроизводит поломку и исправление сборки через MCP, затем проверяет
модельный API на локальном тестовом сервере. Чтобы проверить реальную модель,
задайте `SMELTER_TEST_MODEL_URL` (полный адрес Chat Completions на loopback)
и `SMELTER_TEST_MODEL` (имя модели). Сверяйте объяснения с исходным журналом.

Для отдельных проверок Lode установите `lode` и
`loded` в PATH (или задайте абсолютный путь к серверу в `LODED`). Используется
временный depot на loopback. CI проверяет SHA-256 пакетов Lode 0.5.3 до распаковки.

```sh
node tests/lode.mjs
node tests/m1.mjs --vcs lode
node tests/sources.mjs
node tests/m2.mjs
```

Сквозные тесты сами запускают отдельные процессы в новых временных каталогах
с независимыми сертификатами и портами. Они проверяют сборку, ошибку, отмену
дерева процессов, историю и лог после перезапуска, однократность регистрации
и восстановление после потери связи.

## Лицензия

[MIT](LICENSE) © 2026 hutler.
