# Интеграция Smelter с Lode

В этом руководстве Smelter 1.2.1 получает файлы из Lode 0.5.4, фиксирует ревизию и передаёт результат как артефакт. Сначала вы проверите ветку вручную. Затем сможете подключить Git, автоматический запуск и возврат статуса в Lode Checks для конкретной версии shelf.

[Доступ](#доступ) · [Первая сборка](#первая-сборка) · [Повтор](#как-проверить-повтор) · [Git и Lode](#git-и-lode) · [События](#сборка-ветки-по-событию) · [Проверка shelf](#проверка-shelf) · [Диагностика](#диагностика)

## Что понадобится

- [Сервер Smelter и подключённый агент](user-guide.md#подключение). Для первого примера установите Node.js 24+ на агенте.
- Тестовое депо `game` на действующем сервере [Lode](https://github.com/hutler/Lode), ветка `main` и непустой текстовый файл `marker.txt` в корне ветки. Используйте демонстрационный файл без секретов, его содержимое станет доступно читателям Smelter.
- Клиент `lode` на узлах из таблицы. Для длинных путей на Windows используйте [клиент и сервер 0.5.4](https://github.com/hutler/Lode/releases/tag/lode-v0.5.4). В 0.5.0 нет нужного параметра `shelf show --depot`.
- Для проверок до интеграции потребуется отдельная Linux-машина с Docker. Обычная сборка доверенной ветки обходится без Docker.

Адреса в примерах условные. Замените `https://lode.example.org` на корень вашего сервера, `game` — на имя депо. Три разных значения используются в разных местах.

| Где | Пример | Смысл |
|---|---|---|
| `LODE_SERVER` и `api` | `https://lode.example.org` | Сервер без имени депо |
| `sources[].url` | `https://lode.example.org/game` | URL конкретного депо |
| `sources[].path` и `triggers[].source` | `assets` | Каталог внутри рабочей папки попытки |

## Доступ

| Процесс | Зачем ему Lode | Доступ |
|---|---|---|
| CLI, выполняющий `smelter pipeline` | Разрешить ссылки и снять план, в том числе при `--dry-run` | Клиент `lode` и чтение |
| Сервер `smelter serve` | Разрешить источники для `start`, расписания и событий | Клиент `lode` и чтение. Для опроса API дополнительно `read_token_file` |
| Каждый исполнитель, включая выделенный | Получить точную ревизию перед запуском команды | Клиент `lode` и чтение целевого депо |
| Серверный отправитель статусов | Записать результат в Lode Checks | Отдельный токен `checks` и токен `read` для сверки |
| Автор shelf | Создать или обновить изменение | Собственная учётная запись автора с разрешением на эту операцию |

### Подготовка токенов

Администратор Lode может создать сервисную учётную запись в отдельном доверенном терминале. В примере `admin` — уже существующий владелец, `smelter-worker` — новое имя, а `game=read` даёт чтение депо. Замените владельца и имя под вашу установку. Убедитесь, что CLI подключён к нужному серверу и вы вправе управлять доступом. Если у вас уже есть выданный токен, пропустите этот шаг.

```powershell
$env:LODE_SERVER = 'https://lode.example.org'
$private = "$HOME\SmelterSecrets"
New-Item -ItemType Directory -Path $private -ErrorAction Stop | Out-Null
$path = Join-Path $private 'worker-read.token'
$issued = lode --json admin agent create smelter-worker --owner admin --grant game=read --with-token --scope read | ConvertFrom-Json
if ($LASTEXITCODE -or !$issued.token.token) { throw 'Lode token' }
Set-Content -LiteralPath $path -Value $issued.token.token -NoNewline -Encoding utf8 -ErrorAction Stop
Remove-Variable issued
```

Создавайте каталог в закрытом профиле и проверьте его ACL. Первая команда создания каталога рассчитана на новую установку. При выдаче следующих токенов используйте другие имена и новые файлы. Передавайте каждый файл по доверенному каналу только нужной службе. Не копируйте на агент токен администратора Lode. У регистрационного файла Smelter и токена чтения Lode разное назначение.

### Проверка от имени службы

Выполните проверку **в окружении каждого процесса**, которому требуется CLI Lode. Выберите его собственный файл. На Windows переменные `$env:` действуют на текущую оболочку и запускаемые из неё процессы. Уже работающий агент их не получит. Задайте окружение перед запуском службы или перезапустите её после изменения настроек.

```powershell
$env:LODE_SERVER = 'https://lode.example.org'
$env:LODE_TOKEN_FILE = "$HOME\SmelterSecrets\worker-read.token"
Get-Command lode
lode --version
lode shelf show --help
lode --json whoami
lode --json log --depot game --branch main -n 1
```

В последнем ответе посмотрите `revisions[0].rev`. При ошибке сначала исправьте доступ Lode. Токен не включайте в URL, YAML, команду задания или репозиторий. Для интеграции используйте `LODE_TOKEN_FILE` с абсолютным путём. На тестовой машине допускается HTTP на loopback. За пределами машины используйте HTTPS.

## Первая сборка

Возьмите [examples/lode.yml](../examples/lode.yml) из архива 1.2.1 либо сохраните следующий текст как `lode.yml`. Замените URL на свой.

```yaml
version: 1
sources:
  - kind: lode
    url: https://lode.example.org/game
    branch: main
    path: assets
jobs:
  verify:
    command:
      - node
      - -e
      - |
        const fs = require('node:fs');
        const text = fs.readFileSync('assets/marker.txt', 'utf8');
        if (!text.trim()) throw Error('Empty marker.txt');
        fs.copyFileSync('assets/marker.txt', 'snapshot.txt');
        console.log('Verified marker.txt');
    timeout_secs: 60
    artifacts: [snapshot.txt]
```

Выполняйте команды в каталоге с YAML. Переменные `$ci` и `$data` задаются в [окне клиента](user-guide.md#окно-3-клиент). Для ручной отправки локального плана нужен администратор Smelter. Проверка читает файл без вывода содержимого в журнал.

```powershell
$plan = & $ci --data-dir $data --json pipeline .\lode.yml --dry-run | ConvertFrom-Json
if ($LASTEXITCODE) { throw 'Проверьте YAML и доступ к Lode' }
$plan.sources | Format-Table kind, path, branch, revision
$p = & $ci --data-dir $data --role admin --json pipeline .\lode.yml | ConvertFrom-Json
if ($LASTEXITCODE) { throw 'pipeline' }
$p.plan.sources | Format-Table kind, path, branch, revision
$id = ($p.runs | Where-Object name -eq 'verify').run_id
& $ci --data-dir $data --role reader wait $p.pipeline_id --pipeline --timeout-secs 120
if ($LASTEXITCODE) { throw "inspect pipeline $($p.pipeline_id)" }
& $ci --data-dir $data --role reader logs $id
& $ci --data-dir $data details $p.pipeline_id
& $ci --data-dir $data artifacts $id
& $ci --data-dir $data download $id snapshot.txt --out ".\snapshot-$id.txt"
```

В журнале появится `Verified marker.txt`, а в каталоге клиента — копия исходного файла. Сравните её с файлом **на ревизии из `$p.plan.sources`**. Между `--dry-run` и постановкой в очередь ветка может измениться. Поле `revision` заполняет Smelter.

## Как проверить повтор

1. Сохраните `$p.pipeline_id` и номер ревизии. Дождитесь завершения `verify`.
2. В отдельной рабочей копии тестового депо под учётной записью автора измените `marker.txt` и зафиксируйте изменение в `main`. Убедитесь, что `lode --json log --depot game --branch main -n 1` показывает новую ревизию.
3. В терминале клиента повторите сохранённый план и отправьте новый.

```powershell
$again = & $ci --data-dir $data --json retry $p.pipeline_id | ConvertFrom-Json
$fresh = & $ci --data-dir $data --json pipeline .\lode.yml | ConvertFrom-Json
@($p, $again, $fresh) | ForEach-Object {
    [pscustomobject]@{ Pipeline = $_.pipeline_id; Revision = $_.plan.sources[0].revision }
}
```

На проверочном стенде с содержимым `one` и `two` получилась такая последовательность.

| Запуск | Ревизия | `snapshot.txt` |
|---|---:|---|
| Первый | 2 | `one` |
| `retry` после изменения ветки | 2 | `one` |
| Новый `pipeline` | 3 | `two` |

Для повторного скачивания берите `run_id` из соответствующего нового пайплайна. Если получить зафиксированную ревизию нельзя, попытка завершится ошибкой. Для компилируемых пакетов одинаковые ревизии сами по себе не гарантируют одинаковые байты.

## Git и Lode

Для первого прогона без готовой игры используйте [самодостаточный пример Git и Lode](agents/projects.md) из пакета. Он читает `code/version.txt` и `assets/marker.txt`, сохраняет `pair.txt` и позволяет проверить повтор после смены ревизии.

Размещайте код и контент в непересекающихся каталогах. В примере команда из доверенного репозитория получает каталог ресурсов как аргумент. Замените путь скрипта и имя результата на реальные. На узле разрешения плана и агенте нужны оба клиента и доступ к обоим источникам.

```yaml
version: 1
sources:
  - kind: git
    url: https://github.com/example/game.git
    branch: main
    path: code
  - kind: lode
    url: https://lode.example.org/game
    branch: main
    path: assets
    include: ["Models/**", "Textures/**"]
    exclude: ["Textures/Drafts/**"]
jobs:
  build:
    command: [node, code/tools/build.mjs, assets]
    artifacts: [game.zip]
```

Проверьте полный SHA Git и номер ревизии Lode в `details`. Поля `include` и `exclude` задают view Lode. Поле `stream` нужно только для ветки с назначенным типом `mainline`, `development` или `release`. Для проверки shelf выборка должна включать все изменённые пути. Подробнее о [смешанных исходниках](sources.md).

Для команды [зарегистрируйте проект](automation.md#регистрация-проекта) с доверенным YAML на сервере. Теперь `smelter --role operator start game` обращается к проекту с именем `game`. Доступ к Lode для подготовки этого плана проверяйте у процесса `serve`.

## Сборка ветки по событию

Переходите к автоматике после успешного ручного запуска. На **сервере Smelter** в каталоге данных сохраните доверенную копию `lode.yml` с вашим URL и отдельный `lode-read.token`. Ограничьте доступ учётной записью сервера. Для обычной ветки проверьте, что фиксировать изменения в ней могут только доверенные авторы. В остальных случаях включите `isolated: true` и подготовьте изолированный агент.

**До первого опроса выберите начальную позицию.** При `after: 0` в очередь может попасть вся доступная история. Для начала с текущего состояния получите от Lode значение `next` в ответе `GET /api/v1/depots/game/events` с доступом на чтение. Если история разбита на страницы, дочитайте ленту до конца. Подставьте свой числовой курсор вместо демонстрационного `125` ниже.

В `events.json` добавьте правило в массив `triggers`. Для нового сервера подойдёт весь документ.

```json
{
  "triggers": [
    {
      "id": "game-main",
      "kind": "lode_revision",
      "file": "lode.yml",
      "source": "assets",
      "api": "https://lode.example.org",
      "repository": "game",
      "branch": "main",
      "read_token_file": "lode-read.token",
      "poll_secs": 60,
      "after": 125
    }
  ]
}
```

Перезапустите `serve` с окружением Lode. После тестового изменения в `main` дождитесь опроса и откройте **Runs**. Сравните ревизию шага с ревизией события. Если в YAML есть Git, его ссылка разрешается при постановке в очередь. Файл YAML выбирает администратор сервера. Не подгружайте его из проверяемого изменения.

Вместо опроса или вместе с ним можно использовать вебхук. Укажите в правиле `secret_file` с именем закрытого файла, задайте отдельный общий секрет длиной от 16 байт и перезапустите Smelter. В Lode выберите формат `lode` и событие `revision.created`. Пример адреса для сервера за HTTPS-прокси — `https://ci.example.org/api/v1/hooks/game-main`. При прямом доступе укажите реальный порт. Прокси должен сохранить исходное тело, `X-Lode-Delivery` и `X-Lode-Signature`. Код 202 подтверждает приём цели. Итог смотрите в пайплайне. [Фильтры и повторная доставка](events.md).

## Проверка shelf

Shelf — отложенный набор изменений в Lode. У него есть ID и номер версии. Обновление того же shelf создаёт новую цель для проверки. Успех версии `17@2` ничего не говорит о версии `17@3`.

### 1. Подготовьте исполнителя

На выделенной Linux-машине установите Docker, `lode` и `smelter-agent`. Подготовьте локальный образ с инструментами проверки, без секретов. Для примера ниже достаточно `/bin/sh` и `test`. Выдайте агенту отдельный доступ Lode на чтение на хосте. Передайте сертификат Smelter и одноразовый токен по доверенному каналу.

```bash
export LODE_SERVER=https://lode.example.org
export LODE_TOKEN_FILE="$HOME/ci-secrets/review-read.token"
image=$(docker image inspect --format '{{.Id}}' smelter-review:local) || exit 1
smelter-agent --server https://ci.example.org:7443 --ca ./cert.pem \
  --data-dir ./review-agent --token-file ./review.token --isolation-image "$image"
```

Агенту нужен неизменяемый ID или digest локального образа. При следующих стартах опустите `--token-file`. Контейнер получает рабочие файлы в `/work` без учётных данных VCS и доступа к сети. Не помещайте на эту машину издателя, ключи подписи и доверенные задания. Проверка shelf требует изоляции автоматически. Публикация, Git LFS и подмодули в таком плане запрещены.

### 2. Проверьте shelf вручную

Сохраните на сервере доверенный `review.yml`. В нём нет фиксированного shelf, поскольку для автоматической проверки его подставит правило событий.

```yaml
version: 1
isolated: true
sources:
  - kind: lode
    url: https://lode.example.org/game
    branch: main
    path: assets
jobs:
  inspect:
    command: ["/bin/sh", "-ec", "test -s assets/marker.txt"]
    timeout_secs: 120
```

Для ручной проверки скопируйте этот YAML в локальный `review-once.yml`, подставьте URL и добавьте `shelf: {id: 17, version: 2}` в запись Lode на том же уровне, что и `path`. Подставьте фактические ID и версию.

```powershell
lode --json shelf show 17 --depot game
& $ci --data-dir $data --json pipeline .\review-once.yml --dry-run
& $ci --data-dir $data --json pipeline .\review-once.yml
```

Проверьте в плане базу, версию shelf и `isolated`. Агент сверяет ветку, базу, ID, применённую версию и пути. Если shelf изменился во время подготовки, создайте новый план. Ручная проверка не заменяет правило отправки статуса.

### 3. Верните результат в Lode Checks

На стороне Lode включите `checks = true` в секции `[modules]` файла `loded.toml` и примените конфигурацию сервера. Для отдельной сервисной учётной записи, например `smelter-checks`, оставьте `--grant game=read` и при выдаче токена используйте `--scope checks`. Сохраните его как `lode-checks.token` только на сервере Smelter. Для сверки предоставьте отдельный токен `read`.

В `publishers.json` каталога данных Smelter добавьте отправителя. Это массив, а не объект с полем `triggers`.

```json
[
  {
    "id": "shelf-check",
    "provider": "lode",
    "api": "https://lode.example.org",
    "token_file": "lode-checks.token",
    "read_token_file": "lode-read.token"
  }
]
```

Добавьте следующий **объект** в `triggers` файла `events.json`. Замените значение `after` по правилам первого опроса. Для вебхука вместо опроса укажите `secret_file` и события `shelf.created` и `shelf.updated`. Адрес получателя заканчивается на `/api/v1/hooks/game-shelf`.

```json
{
  "id": "game-shelf",
  "kind": "lode_shelf",
  "file": "review.yml",
  "source": "assets",
  "api": "https://lode.example.org",
  "repository": "game",
  "branch": "main",
  "publisher": "shelf-check",
  "check": "ci/game",
  "read_token_file": "lode-read.token",
  "poll_secs": 30,
  "after": 125
}
```

Значения `publisher` и `id` отправителя должны совпадать, как и корни `api`. Поле `check` задаёт уникальное имя проверки в данном репозитории. Перезапустите Smelter. Сначала подтвердите работу на тестовом shelf, а затем закрепите в политике ветки Lode имя проверки и фактического отправителя `reporter`.

### 4. Сверьте результат

Попросите автора создать тестовый shelf с пустым `marker.txt`, затем после завершения проверки обновить его непустым файлом. При исправной инфраструктуре проверка `test -s` должна вернуть `failure` для первой версии и `success` для следующей. Для примера с ID 17 выполните

```powershell
lode --json checks '17@1' --depot game
lode --json checks '17@2' --depot game
```

Сверьте `name`, `reporter`, `state` и ID пайплайна в `summary`. Сначала отправляется `pending`, затем итог. При отмене ожидается `cancelled`. Повтор через `retry` воспроизводит снимок без публикации новой проверки. [Подробности сверки](checks.md#сверка-результата).

## Диагностика

| Наблюдение | Проверка |
|---|---|
| `usage` у `shelf show` | Найдите реальный исполняемый файл через `Get-Command lode` или `command -v lode` под учётной записью службы. Проверьте поддержку `--depot`. |
| `--dry-run` успешен, агент не может получить файлы | Проверьте `whoami`, `log` и доступ к файлу токена на машине агента. У CLI и агента разные процессы и настройки. |
| `pipeline` работает, `start` не работает | Проверьте реестр проектов, доверенный YAML и окружение `serve`. |
| Нет событий | Сверьте `api`, `repository`, `branch`, `source`, курсор и сообщения `trigger game-main`. Для вебхука 401 проверьте секрет и заголовки. |
| Shelf остаётся в очереди | Проверьте регистрацию отдельного агента, локальный образ, Docker и требования шага. |
| Отклонена версия или набор файлов | Сравните текущий shelf с сохранённым планом, исключения view и тип потока. Для изменённого shelf создайте новый план. |
| В Smelter успех, в Lode нет результата | Проверьте модуль Checks, область `checks`, доступ на чтение и конкретную версию. При `delivery unconfirmed` сервер повторяет сверку через 30 секунд. |

Для локальной диагностики настоящей рабочей копии можно вызвать `& $ci lode-inspect --workspace ./content --url https://lode.example.org/game --shelf 17`. Команда показывает историю, изменения, блокировки, view и diff. Перед передачей отчёта убедитесь, что в нём нет закрытого содержимого.

[Руководство пользователя](user-guide.md) · [Изоляция](sources.md#выделенный-агент-для-проверок) · [Проверка с временным депо](development.md#проверки) · [Сквозной сценарий с Git и Lode](../tests/m6.mjs)
