# Smelter M10 · стенд с PSina

Инструкция для кандидата M10. [Все шесть решений утверждены](m10-contract.md). Версия 1.4.1 остаётся на [F14](psina.md). На ней команды M10 недоступны. Устанавливайте кандидат в **отдельный корень**. Не указывайте рабочую базу, боевой SteamCMD или чужие ключи. Для первой проверки достаточно одноразового сервера, двух проектов и одного сетевого исполнителя.

## Повторяемая проверка

Для постоянного тестового каталога на Ubuntu 24.04 x64 с общей PSina используйте [комплект LAN](../../lan-kit/README.md). Он включает подписанный слот M10, автономный Node.js, проверку сертификатов и запуск портала. Его не следует запускать на том же адресе и порту одновременно с одноразовой демонстрацией.

Для одной сессии PSina с переходом Shnir → Smelter → Lode используйте также [совместную проверку M10](m10-joint.md). Она добавляет два клиента и проверяет доступ к реальной попытке в браузере.

Используйте [кандидат PSina-2te](https://github.com/hutler/PSina/tree/ccb3e6372ab0e0a936139588649ee8385984e5bf) и эту ревизию Smelter. В CI закреплён `ccb3e6372ab0e0a936139588649ee8385984e5bf`. От локально проверенного `6bdca6f` он отличается одним тестом PSina. Нужны Node.js 24 или 26, Rust stable, Git, CMake, компилятор C++, Lode CLI и loded с поддержкой 0.5.4. Для Windows нужен также доступ к инструментам Visual Studio. Все пути ниже абсолютные. Команды для PowerShell 7 выполняются из корня Smelter.

```powershell
$peer = 'D:/lab/psina'
$env:CARGO_PROFILE_DEV_DEBUG = '0'
$env:CARGO_PROFILE_TEST_DEBUG = '0'
$env:LODED = 'D:/lab/tools/loded.exe'
$env:SMELTER_M10_TIDE = '1'
$env:SMELTER_CHROME = 'C:/Program Files/Google/Chrome/Application/chrome.exe'
$env:SMELTER_PLAYWRIGHT = 'D:/lab/browser/node_modules/playwright-core'
npm install --prefix D:/lab/browser --ignore-scripts --no-save playwright-core@1.65.2
Push-Location $peer
npm ci --ignore-scripts --no-audit --no-fund
cargo build --locked --example lab-cert --bin psina
Pop-Location
npm --prefix web ci
npm --prefix web run build
cargo build --locked --workspace
node tests/m10-policy.mjs
node tests/m10-site.mjs $peer
```

При любой ошибке остановите последовательность. В Linux укажите абсолютные пути этой ОС, в том числе исполняемый Chromium. Не задавайте `CARGO_TARGET_DIR` для этих команд. Сценарий сам поднимает локальный PostgreSQL и PSina, выпускает временный ключ, устанавливает сервер, привязывает клиента, подтверждает режим и назначает права. В Chrome ожидается строка `Chrome headless`. При включённом Tide ожидаются контрольная сумма архива после продвижения обеих HEAD, две квитанции работника, проверка отзыва службы и результат сверки доставки. Итоговый JSON содержит `ok=true`, `projects=2`, `extension="live"`. Код выхода 0 означает успех этого сценария. Отдельно запустите `node tests/m10-operations.mjs`, `node tests/m10-worker.mjs` и `node tests/m10-worker.mjs --vcs lode`.

С PSina `6d813f7` используйте только `node tests/m10-site.mjs PATH_TO_OLD_PSINA --baseline`. Этот сценарий проверяет отказ старого сервера на запрос расширения, затем подставляет ответ совместимости для проверки клиентской части. В результате будет `extension="simulated"`. В поставляемом хосте такой опции нет.

## Собственный одноразовый стенд

1. Установите [подписанный сервер формата 2](../install.md#подписанный-комплект-m10). Инициализируйте чистый каталог `ROOT/data` и зарегистрируйте проект с локальным планом по [руководству установки](../install.md). Остановите обычный сервер. Копии старых каталогов требуют [отдельной процедуры](../agents/disaster-recovery.md). Права администратора нужны для каталогов программ и данных. Защитите их от записи исполнителем сборок.
2. Администратор PSina создаёт проект, установку продукта `smelter`, закрепляет отпечаток клиентского сертификата mTLS и владельца, регистрирует отдельный web-клиент для `https://ci.example.org/callback` и `https://ci.example.org/backchannel`, выполняет `bind-client`. Версии адаптера, контракта и возможностей соответственно `1.0`, `1`, `1`. В `map` укажите точное имя проекта Smelter как `local_project`. Для операций проекта используйте то же имя в `object_id`. Для чтения пакета укажите `channel` и `qa`. Полная [матрица](m10-examples.json) не является назначением. Назначайте только необходимые действия. Точный пример регистрации на одноразовых данных есть в [m10-site.mjs](../../tests/m10-site.mjs).
3. Установите доверенную копию SDK PSina с зависимостями из lock-файла. Файлы `examples/oidc`, `examples/adapter` и `adapters/smelter/bridge.mjs` исполняются на сервере. Защитите копию от изменения, зафиксируйте SHA. Задайте доверенный PATH к Git и Lode. Для Lode дополнительно поддерживаются `LODE_SERVER`, `LODE_CONFIG_DIR`, `LODE_TOKEN_FILE`. Рабочий процесс не получает доступ к каталогу оператора.
4. Создайте закрытый файл оператора. Пример содержит только пути и идентификаторы. Замените условные значения. Файл `secret` содержит секрет OIDC-клиента. CA должен подтверждать оба адреса PSina. Для внешнего имени настройте отдельный HTTPS-сертификат и доверенный прокси, сохраняющий Host и Origin. Хост по умолчанию слушает loopback. Не публикуйте его stdin, stdout, файлы состояния, журналы и ключи.

```json
{
  "version": 1,
  "root": "D:/lab/installed",
  "setup": "D:/lab/installed/smelter-setup.exe",
  "psina": "D:/lab/psina",
  "file": "D:/lab/private/adapter.sqlite",
  "publisherFile": "D:/lab/private/publisher.sqlite",
  "installation": "ci-a",
  "issuer": "https://accounts.example.org",
  "origin": "https://adapter.example.org",
  "clientId": "ci-a-web",
  "redirectUri": "https://ci.example.org/callback",
  "secret": "D:/lab/private/oidc.txt",
  "ca": "D:/lab/private/ca.pem",
  "cert": "D:/lab/private/adapter.pem",
  "key": "D:/lab/private/adapter-key.pem",
  "webCert": "D:/lab/private/ci.pem",
  "webKey": "D:/lab/private/ci-key.pem",
  "accounts": [
    {
      "subject": "SUBJECT_FROM_PSINA",
      "local_id": "artist",
      "memberships": [
        {
          "project_id": "tide",
          "local_project": "Tide",
          "rights": ["runs.read", "logs.read", "build.start", "channel.package"],
          "channels": ["qa"]
        }
      ]
    }
  ],
  "executors": []
}
```

### Привязка и режим

Перед каждым запуском сверяйте контрольную сумму доверенного setup. Получайте путь к скрипту только из текущего проверенного слота.

```powershell
$root = 'D:/lab/installed'
$config = 'D:/lab/private/operator.json'
$binary = & "$root/smelter-setup.exe" path $root
if ($LASTEXITCODE -ne 0) { throw 'Проверка установки не прошла' }
$hostScript = Join-Path (Split-Path $binary) 'scripts/m10-host.mjs'
```

Пользователь начинает привязку в PSina. Локальный администратор проверяет личность владельца учётной записи и точное соответствие `subject`. Имя и почта сами по себе недостаточны. В закрытой консоли передайте через stdin JSON действия `prove` с полями `id`, `challenge`, `subject`, `local_id`, `confirmed=true`. Пользователь сверяет результат в PSina и подтверждает согласие. После этого передайте `activate` с тем же `id`, `subject`, `local_id`, `confirmed=true` и сохранённым уникальным UUID `receipt_id`. Сохраните тот же ID при сверке после сбоя.

```powershell
Get-Content -Raw D:/lab/private/prove.json | node $hostScript $config link
Get-Content -Raw D:/lab/private/activate.json | node $hostScript $config link
node $hostScript $config inspect
Get-Content -Raw D:/lab/private/pilot.json | node $hostScript $config inventory
node $hostScript $config status
```

В каждом входном файле нужен объект JSON в UTF-8 без BOM. Укажите `action` равным `prove` или `activate` для команд link. Пример запроса инвентаризации после сверки плана восстановления и отчёта inspect выглядит так.

```json
{"mode":"pilot","pilot":["artist"],"report_hash":"HASH_FROM_INSPECT","recovery_verified":true}
```

До команды status владелец подтверждает в PSina `mode` с выданным `inventory_id`, тем же списком и режимом. Повторите цикл inspect, inventory, подтверждение владельца и status для `managed` с пустым `pilot`. Только после подтверждения текущей позиции и `ready=true` разрешён запуск хоста. Прямой переход из автономного режима закрыт. После команды inspect при повторном открытии базы нужна синхронизация. Локальный файл привязки `.binding` закрепляет issuer, установку, клиент и адреса. Не удаляйте его для обхода несовпадения.

### Сеанс, очередь и внешний результат

```powershell
node $hostScript $config serve
```

Администратор PSina выдаёт человеку проектные права. Нужен как минимум `runs.read` для выбора проекта. Пользователь открывает адрес хоста, входит через PSina и выбирает проект. Ссылка вида `/#build=<URL-encoded JSON>` содержит [координаты конкретной попытки](build-card.json). Сервер сверяет установку и активный проект перед чтением. При переключении прекращается доступ по предыдущему контексту. Для новых назначений выполните новый вход. Неподдерживаемые действия, в том числе глобальный просмотр и MCP, закрыты. Автоматический переход к общим ключам при обрыве связи отсутствует.

Закрытая консоль serve принимает по одному JSON на строку. Поддерживаются `{"op":"status"}`, `{"op":"inspect"}`, `{"op":"stop"}`. Во время работы используйте эту консоль, второй процесс не сможет открыть базу. При отказе возвращается `{"ok":false,"code":"unavailable"}`. Для разовой команды код процесса равен 1. Проверьте текущий слот, монопольный доступ к каталогу, цепочки TLS, клиент PSina, снимок и журнал незавершённых действий. Не повторяйте запись с новым ID.

- Владелец регистрирует в PSina отдельное удостоверение `worker`. Узел подписывает вызов PSina `prove-key`. Введите в закрытой консоли `op=prove-key`, `executor_id` и подписанный объект `proof`. Хост сверит тип запроса, установку и открытый ключ, затем передаст подпись по mTLS. Локальная запись в `executors` содержит `kind`, `executor_id`, `owner_id`, `version`, `public_key`, `project_id`, `local_project`, `operations=["worker.claim","worker.submit"]`, `isolation`, допустимые `capabilities` и абсолютный `tokenFile` для нового файла. Настройте один активный проект слушателя на процесс. Введите `op=enroll`, ID исполнителя и две записи `claim`, `submit` с разными `grant_id` и их `generation` из одного поручения. Сохраните выданный файл на узле вне workspace. Приватный ключ PKCS#8 DER остаётся на узле. Команда запуска — `smelter-agent --server https://HOST:PORT --ca CERT.pem --managed --worker-key KEY.der --token-file SESSION.json --data-dir PRIVATE_DIR`. Адрес и порт берите из результата enroll. [Проверка исполнителя](../../tests/m10-worker-helper.mjs) использует loopback. Для снятия регистрации используйте `op=revoke-worker` и `executor_id`.
- Для службы, агента и читателя пакета используйте `op=machine` с заранее зарегистрированным `executor_id`, отдельными подписанными `proof` и `continuation`. Локальный список операций ограничен ролью. Для неоднозначной записи используйте `op=reconcile`, исходный `request_id`, проверенный владельцем ответ PSina `status` по исходному grant и `confirmed=true`. Повторяется только квитанция.
- Для тестового издателя сначала настройте отдельный пустой локальный приёмник через `op=configure`, `project`, `target`, абсолютный `directory`, `confirmed=true`. Каждая активация даёт новую ревизию. Пример создания подписей и локального согласования точного пакета для `op=deliver` приведён в [m10-grants.mjs](../../tests/m10-grants.mjs). При потере подтверждения сверяйте файл приёмника через `op=resolve`, исходный `request_id` и `confirmed=true`. При доказанном отсутствии эффекта укажите также `absent=true`. Не используйте каталог приёмника для сторонних файлов. Реальные магазины не вызываются.
- После восстановления проверьте отзыв старых удостоверений, ротацию и сверку квитанций. У команды `recover` на stdin обязательны текущие `inventory_id`, `recovery_id`, `report_hash` и явные подтверждения `revoked`, `rotated`, `reconciled`, `confirmed`. Пока PSina не подтверждает исходный контекст, оставьте каталог в карантине. [Подробнее о восстановлении](../agents/disaster-recovery.md).
