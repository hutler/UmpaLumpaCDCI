# Сборка и тестирование Smelter

Для M9 см. [контракт ускорителей](accelerators.md) и [проверки Unreal](uba.md).
После сборки выполните `node tests/m9.mjs`. Задайте `SMELTER_M9_FROM` равным
пути к распакованному проверенному выпуску 1.2.2 для проверки смешанных версий.
При заданном `SMELTER_CHROME` нужен также доступный через `NODE_PATH` пакет
`playwright-core`. В CI обе переменные заданы. Для базовых проверок не нужны
Unreal, учётная запись Horde или доступ к удалённой ферме.

Проект M7 вынесен в [границы доверия расширений](extensions/trust.md) и
[протокол v1 с проверяемыми примерами](extensions/protocol.md).
Для сборки и запуска Smelter 1.3.0 расширения не нужны.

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

## Проверка комплекта инструкций

Используйте доверенную рабочую копию. Тест исполняет блоки из документации.
После сборки на Windows x64 с PowerShell 7 или Ubuntu 24.04 x64 с Bash и Python 3
выполните из корня проекта следующие команды. В PATH нужны Git, tar и Node.js 24+.

```sh
npm --prefix sdk ci --ignore-scripts
node tests/agent-package.mjs --bin-dir target/debug
```

Тест создаёт одноразовый ключ вне Git, подписывает четыре программы, добавляет
документацию и автономный SDK, упаковывает и распаковывает ZIP или tar.gz.
Он проверяет локальные ссылки с учётом регистра, якоря, примеры для текущей ОС,
установку, задание, повторный запуск с тем же ID и скачивание результата проекта demo. Закрытый ключ не входит в архив.
Для отдельного опыта добавьте `--out НОВЫЙ_КАТАЛОГ --previous-dir КАТАЛОГ_1.2.2`.
Укажите распакованный и проверенный выпуск для своей ОС. Тест заново подписывает
копии его программ лабораторным ключом. До использования дождитесь успешного
завершения и проверьте наличие `trust.json`. Храните контрольные значения отдельно.
Не публикуйте тестовые пакеты. Удалите каталог опыта после сверки результатов.

При подготовке выпуска выполните `node scripts/package-guides.mjs КАТАЛОГ`
после создания манифеста в новом каталоге с подписанными программами.
Команда берёт документацию и примеры из отслеживаемых файлов рабочей копии.
Запускайте её из чистого Git checkout с подготовленным SDK. Отдельно добавьте
актуальные уведомления о лицензиях зависимостей перед архивацией.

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
`.smelter/cert.pem` перед вводом токена из `.smelter/reader.token`.
Не передавайте токены в URL, аргументах команд сборки или логах.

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
node tests/log-contention.mjs
node tests/recovery.mjs
node tests/scheduler.mjs
node tests/artifacts.mjs
node tests/m1.mjs
node tests/m3.mjs
node tests/m4.mjs
node tests/install.mjs
node tests/m5.mjs
node tests/operations.mjs
```

Для игровых проверок нужен также компилятор C++17. В [инструкции по тестам](game-testing.md)
описаны отдельные прогоны на GPU и с установленным Unreal Engine.

Для Git-сценария нужен Git CLI. Проверка M3 также требует CMake и компилятор C.
Она воспроизводит поломку и исправление сборки через MCP, затем проверяет
модельный API на локальном тестовом сервере. Чтобы проверить реальную модель,
задайте `SMELTER_TEST_MODEL_URL` (полный адрес Chat Completions на loopback)
и `SMELTER_TEST_MODEL` (имя модели). Сверяйте объяснения с исходным журналом.

Для отдельных проверок Lode установите `lode` и
`loded` в PATH (или задайте абсолютный путь к серверу в `LODED`). Используется
временный depot на loopback. CI проверяет SHA-256 пакетов Lode перед распаковкой.
На Windows и Linux CI использует Lode 0.5.4. На Linux также выполняется
[сборка двух версий shelf в Docker](acceptance.md#сборка-из-shelf-в-docker).
Windows CI запускает эти тесты с длинными `TEMP` и `TMP`. Для установки и сборки
стенд выбирает более короткий из каталогов `%LOCALAPPDATA%` и временных файлов.
Дочерние процессы наследуют исходные `TEMP` и `TMP`. Тесты Git и Lode отдельно
проверяют работу с кэшем по пути длиной не менее 260 символов.

```sh
node tests/lode.mjs
node tests/m1.mjs --vcs lode
node tests/sources.mjs
node tests/m2.mjs
node tests/m6.mjs
```

Сквозные тесты сами запускают отдельные процессы в новых временных каталогах
с независимыми сертификатами и портами. Они проверяют сборку, ошибку, отмену
дерева процессов, историю и лог после перезапуска, однократность регистрации
и восстановление после потери связи.
