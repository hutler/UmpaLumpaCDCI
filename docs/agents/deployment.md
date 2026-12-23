# Установка и повторный запуск

Сначала определите [права](security.md) и [размещение ролей](networking.md). Здесь показан одноразовый стенд на одной машине без внешних подключений. Разделяйте учётные записи в рабочей среде. Не запускайте сервер или задания с системными привилегиями. В пакете есть всё для первой команды без Node.js. Для дальнейших проектов установите Node.js 24+ на исполнителе до его запуска.

Выберите блоки одной ОС. PowerShell 7 работает в отдельной сессии с `$ErrorActionPreference = 'Stop'`, Bash — в отдельном скрипте с `set -euo pipefail` и `umask 077`. Учитывайте код процесса сразу после вызова. Любая непредвиденная ошибка останавливает последовательность. Перед сменой терминала перенесите только пути и параметры его роли. Команды для владельца сервера с ролью admin выполняйте в доверенной сессии по [согласованным правилам](security.md).

## Пути и проверка пакета

Задайте абсолютные пути в существующих закрытых родительских каталогах. Избегайте длинных путей на Windows. Для примеров подходят следующие значения на обеих ОС.

| Переменная | Пример |
|---|---|
| `$archive` | Полный путь к скачанному архиву |
| `$pkg` | `$HOME/Smelter-1.2.2` |
| `$s`, `$a`, `$p` | `$HOME/SmelterServer`, `$HOME/SmelterAgent`, `$HOME/SmelterPublisher` |
| `$data` | `$s/data` |
| `$adminClient`, `$client` | `$HOME/SmelterAdmin` и `$HOME/SmelterClient`, отдельные каталоги данных клиентов |
| `$dns`, `$listen`, `$url` | `localhost`, `127.0.0.1:7443`, `https://localhost:7443` |

Получите доверенные `$archiveSha`, `$setupSha`, `$key` до вызова команд. Каждое значение — ровно 64 строчные шестнадцатеричные цифры. Сверьте архив с `SHA256SUMS.txt`. Для тестового кандидата значения выдаёт организатор испытания. Не извлекайте ключ из проверяемого пакета. Для уже проверенной установки без обновления перейдите к проверке путей.

```powershell
$ErrorActionPreference = 'Stop'
foreach ($v in @($archiveSha,$setupSha,$key)) {
  if ($v -cnotmatch '^[0-9a-f]{64}$') { throw 'trust input' }
}
if ((Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash -ne $archiveSha) { throw 'archive' }
if (Test-Path -LiteralPath $pkg) { throw 'choose new package directory' }
Expand-Archive -LiteralPath $archive -DestinationPath $pkg
$setup = "$pkg\smelter-setup.exe"
if ((Get-FileHash -LiteralPath $setup -Algorithm SHA256).Hash -ne $setupSha) { throw 'setup' }
$version = & $setup --version
if ($LASTEXITCODE -ne 0 -or $version -ne 'smelter-setup 1.2.2') { throw 'version' }
```

```bash
set -euo pipefail
umask 077
for v in "$archiveSha" "$setupSha" "$key"; do
  [[ "$v" =~ ^[0-9a-f]{64}$ ]] || exit 1
done
test "$(sha256sum < "$archive" | cut -d' ' -f1)" = "$archiveSha"
mkdir -- "$pkg"
tar -xzf "$archive" -C "$pkg"
setup="$pkg/smelter-setup"
test "$(sha256sum < "$setup" | cut -d' ' -f1)" = "$setupSha"
chmod u+x "$setup"
test "$("$setup" --version)" = 'smelter-setup 1.2.2'
```

При неверном хеше или версии не запускайте непроверенные программы. Если только распаковка прервалась, сохраните её отдельно и повторите в новом каталоге. Установщик проверит Ed25519 и хеши программ роли при установке.

## Установка ролей

Только для новых корней. На раздельных узлах выполняйте строку своей роли под соответствующим владельцем. Если одна роль уже установлена, не выполняйте общий блок, проверьте её через `path` и установите только согласованную недостающую роль. Не заменяйте существующий каталог, даже пустой. Не запускайте две установки одной роли одновременно.

```powershell
if ((Test-Path -LiteralPath $s) -or (Test-Path -LiteralPath $a)) { throw 'inspect existing roles' }
& $setup install $s --component server --package $pkg --key $key
if ($LASTEXITCODE -ne 0) { throw 'server install' }
& $setup install $a --component agent --package $pkg --key $key
if ($LASTEXITCODE -ne 0) { throw 'agent install' }
```

```bash
set -euo pipefail
test ! -e "$s" && test ! -e "$a" || exit 1
"$setup" install "$s" --component server --package "$pkg" --key "$key"
"$setup" install "$a" --component agent --package "$pkg" --key "$key"
```

## Установка издателя

Опционально, только при явном поручении. Установите в отдельный каталог. Никаких токенов, целей и публикаций этот шаг не создаёт. Для настройки смотрите [контроль доставки](extensions.md).

```powershell
if (Test-Path -LiteralPath $p) { throw 'inspect existing publisher' }
& $setup install $p --component publisher --package $pkg --key $key
if ($LASTEXITCODE -ne 0) { throw 'publisher install' }
$pub = & "$p\smelter-setup.exe" path $p
if ($LASTEXITCODE -ne 0 -or !$pub) { throw 'publisher path' }
$version = & $pub --version
if ($LASTEXITCODE -ne 0 -or $version -ne 'smelter 1.2.2') { throw 'publisher version' }
```

```bash
set -euo pipefail
test ! -e "$p"
"$setup" install "$p" --component publisher --package "$pkg" --key "$key"
pub=$("$p/smelter-setup" path "$p")
test "$("$pub" --version)" = 'smelter 1.2.2'
```

## Проверка путей

Убедитесь, что владелец, корень и происхождение установки известны. Для существующей установки проверьте локально поле `component` в `installation.json`. Сервер и издатель оба используют `smelter`. Не запускайте программу из чужого каталога. Установленный `smelter-setup path` проверяет активную версию. При незнакомой версии или несовпадении роли остановитесь, для планового обновления см. [обслуживание](administration.md).

```powershell
$data = "$s\data"
$ci = & "$s\smelter-setup.exe" path $s
if ($LASTEXITCODE -ne 0 -or !$ci) { throw 'server path' }
$version = & $ci --version
if ($LASTEXITCODE -ne 0 -or $version -ne 'smelter 1.2.2') { throw 'server version' }
$worker = & "$a\smelter-setup.exe" path $a
if ($LASTEXITCODE -ne 0 -or !$worker) { throw 'agent path' }
$version = & $worker --version
if ($LASTEXITCODE -ne 0 -or $version -ne 'smelter-agent 1.2.2') { throw 'agent version' }
```

```bash
set -euo pipefail
data="$s/data"
ci=$("$s/smelter-setup" path "$s")
test "$("$ci" --version)" = 'smelter 1.2.2'
worker=$("$a/smelter-setup" path "$a")
test "$("$worker" --version)" = 'smelter-agent 1.2.2'
```

## Первый запуск сервера

Выполните `init` только на новом сервере после согласования DNS-имени. Убедитесь, что установщик создал пустой каталог данных и это первая инициализация. Если прежние данные исчезли, перейдите к [восстановлению](disaster-recovery.md). Не инициализируйте заново. При уже созданных ключах и токенах пропустите этот блок.

```powershell
if (!(Test-Path -LiteralPath $data -PathType Container) -or (Get-ChildItem -LiteralPath $data -Force)) { throw 'inspect data' }
& $ci --data-dir $data init --host $dns
if ($LASTEXITCODE -ne 0) { throw 'init' }
```

```bash
set -euo pipefail
test -d "$data"
entries=$(find "$data" -mindepth 1 -maxdepth 1 -print -quit)
test -z "$entries"
"$ci" --data-dir "$data" init --host "$dns"
```

## Проверка остановленного сервера

Проверьте `doctor` под владельцем процесса до `serve`. Для работающего сервера перейдите сразу к проверке связи. Команда пробует занять порт, не запускайте её для диагностики живого процесса. Отсутствие базы до первого запуска допустимо.

```powershell
$report = & $ci --data-dir $data --json doctor --listen $listen --host $dns | ConvertFrom-Json
if ($LASTEXITCODE -ne 0 -or !$report.ok) { throw 'inspect doctor checks' }
```

```bash
set -euo pipefail
"$ci" --data-dir "$data" --json doctor --listen "$listen" --host "$dns"
```

Продолжайте только при коде 0 и `ok=true`. При `port_in_use` или `data_in_use` выясните владельца ресурса. Не останавливайте чужие процессы и не выбирайте новый адрес самовольно. При ошибке сертификата, ключа или схемы см. [разбор отказов](troubleshooting.md).

## Запуск сервера

В терминале сервера выполните команду в переднем плане. Подготовьте доступ к Git и Lode до запуска, если он предусмотрен [проектом](projects.md). Терминал должен оставаться открытым.

```powershell
& $ci --data-dir $data serve --listen $listen
if ($LASTEXITCODE -ne 0) { throw 'serve stopped' }
```

```bash
"$ci" --data-dir "$data" serve --listen "$listen"
```

Дождитесь `Smelter listening` на согласованном адресе, для локального теста до 30 секунд. Если процесс завершился или срок истёк, сверьте журнал и состояние перед повтором. В отдельной доверенной сессии подготовьте `$adminClient`. Для нового тестового стенда владелец создаёт закрытый каталог и помещает туда только `cert.pem` и `admin.token` из `$data`, без вывода содержимого. Оставьте каталог на сервере. Для обычных запросов подготовьте аналогично `$client` с `cert.pem` и `operator.token`. Не копируйте весь `data`.

## Регистрация исполнителя

Только если у этого нового исполнителя нет `agent.json`. Сначала подтвердите доступ к API. Получите одноразовый токен на сервере в **новый** файл. Нельзя вызывать `token` без `--out`. Если выдача прервалась, проверьте результат у владельца, не выпускайте второй токен вслепую.

```powershell
$admin = @('--server',$url,'--data-dir',$adminClient,'--role','admin','--json')
$before = & $ci @admin queue | ConvertFrom-Json
if ($LASTEXITCODE -ne 0 -or $null -eq $before.agents) { throw 'server API' }
$ticket = "$adminClient\enroll.token"
if (Test-Path -LiteralPath $ticket) { throw 'inspect previous ticket' }
& $ci @admin token --out $ticket
if ($LASTEXITCODE -ne 0) { throw 'token' }
```

```bash
set -euo pipefail
umask 077
"$ci" --server "$url" --data-dir "$adminClient" --role admin --json queue
ticket="$adminClient/enroll.token"
test ! -e "$ticket"
"$ci" --server "$url" --data-dir "$adminClient" --role admin --json token --out "$ticket"
```

За 10 минут доставьте только `cert.pem` и `enroll.token` по согласованному защищённому каналу в закрытый каталог `$a/data` исполнителя с правами чтения его владельца. Сверьте отпечаток сертификата. На одноразовом локальном стенде допустимо копирование этих двух файлов владельцем в новые файлы. Существующий сертификат не заменяйте автоматически. Удалите свои копии одноразового токена после подтверждения регистрации.

## Подключение исполнителя

Откройте отдельный терминал исполнителя, задайте `$url` и `$a`, получите заново `$worker`. Указывайте локальные пути. Используйте согласованные метки при первом и повторных запусках. Для отдельного изолированного профиля следуйте [сетевой инструкции](networking.md).

```powershell
if (Test-Path -LiteralPath "$a\data\agent.json") { throw 'already registered' }
$env:PATH = "$(Split-Path $worker);$env:PATH"
& $worker --server $url --data-dir "$a\data" --ca "$a\data\cert.pem" --token-file "$a\data\enroll.token"
if ($LASTEXITCODE -ne 0) { throw 'agent stopped' }
```

```bash
set -euo pipefail
test ! -e "$a/data/agent.json"
export PATH="$(dirname "$worker"):$PATH"
"$worker" --server "$url" --data-dir "$a/data" --ca "$a/data/cert.pem" --token-file "$a/data/enroll.token"
```

Ожидайте до 30 секунд сообщения `Agent … connected` на сервере, нового ID в `queue` и файла `agent.json` на узле. При ошибке сначала сверьте адрес и состояние регистрации. Не передавайте `agent.json` или другие секреты в чат.

## Проверка задания

Проведите тест на одноразовом локальном стенде с одним доверенным исполнителем. Выполняйте на доверенной машине владельца с разрешением на `run`. Для проверки JSON в Bash нужен `python3`. `whoami` входит в обычные Windows и Ubuntu. На рабочей машине с несколькими исполнителями используйте [задание с меткой](networking.md). Не выгружайте имя пользователя из журнала.

```powershell
$op = @('--server',$url,'--data-dir',$client,'--role','operator','--json')
$admin = @('--server',$url,'--data-dir',$adminClient,'--role','admin','--json')
$q = & $ci @op queue | ConvertFrom-Json
if ($LASTEXITCODE -ne 0 -or $q.agents.Count -ne 1 -or !$q.agents[0].id) { throw 'queue' }
$id = $q.agents[0].id
$run = & $ci @admin run -- whoami.exe | ConvertFrom-Json
if ($LASTEXITCODE -ne 0 -or !$run.run_id) { throw 'inspect history' }
$runId = $run.run_id
$result = & $ci @op wait $runId --timeout-secs 120 | ConvertFrom-Json
$rc = $LASTEXITCODE
if ($rc -ne 0 -or $result.status -ne 'succeeded' -or $result.exit_code -ne 0 -or $result.agent_id -ne $id) { throw "inspect run $runId, wait $rc" }
```

```bash
set -euo pipefail
op=(--server "$url" --data-dir "$client" --role operator --json)
admin=(--server "$url" --data-dir "$adminClient" --role admin --json)
id=$("$ci" "${op[@]}" queue | python3 -c 'import json,sys
agent, = json.load(sys.stdin)["agents"]
print(agent["id"])')
test -n "$id"
runId=$("$ci" "${admin[@]}" run -- whoami | python3 -c 'import json,sys; print(json.load(sys.stdin)["run_id"])')
test -n "$runId"
rc=0
result=$("$ci" "${op[@]}" wait "$runId" --timeout-secs 120) || rc=$?
if (( rc != 0 )); then echo "inspect run $runId, wait $rc" >&2; exit "$rc"; fi
python3 -c 'import json,sys
r=json.load(sys.stdin)
sys.exit(0 if r["status"]=="succeeded" and r["exit_code"]==0 and r["agent_id"]==sys.argv[1] else 1)' "$id" <<< "$result"
```

Сохраните `$id` исполнителя и `$runId` попытки в закрытом журнале. При таймауте (код 6) запросите `status RUN_ID`, `queue` и диагностику, не создавайте дубликат. Если ответ на `run` потерян, установите судьбу команды через историю вместе с владельцем. Успешный `status` подтверждает чтение, проверяйте ещё и состояние самой попытки.

## Повторный запуск

Сохраняйте ручной режим, если его выбрал владелец. Сверяйте ID с [историей контактов](monitoring.md). При отзыве регистрации не запускайте старый профиль. Если очередь недоступна, проверьте доступ к API отдельно от состояния исполнителя.

На выделенной сборочной машине возможный вариант автоматизации — внешняя служба под отдельной непривилегированной учётной записью. Установщик её не создаёт. До согласования проверьте, что процесс сможет запускаться без входа пользователя, читать собственные профили Git и Lode, находить SDK и рабочий диск. Тесты, требующие интерактивного рабочего стола, оставьте в пользовательском сеансе. Для службы заранее определите журналы, задержку перезапуска, проверку готовности по ID и порядок [обслуживания](administration.md). Исключите одновременный запуск службой и вручную.

1. Для плановой остановки с разрешения владельца прекратите новые запуски. Выполните [вывод из очереди](administration.md) для каждого ID, запишите, кто уже был в обслуживании. Дождитесь `ready_to_stop=true` и окончания активных операций. При истечении согласованного времени остановите процедуру. Сначала завершите свои процессы исполнителей через Ctrl+C в их терминалах, затем так же сервер. Убедитесь в выходе процессов. Не прерывайте других владельцев. Установщик не включает автозапуск.
2. После перезагрузки восстановите пути, адрес, владельцев и окружение ролей. Повторите **Проверку путей**. При уже работающем сервере проверьте его `queue`, не запускайте второй процесс. Если он остановлен и данные целы, повторите **Проверку остановленного сервера** и **Запуск сервера**. Не выполняйте `init`.
3. Проверьте прежний URL, CA, метки и отсутствие второго экземпляра исполнителя. В его терминале для обычного локального профиля выполните следующий блок с прежним `agent.json`. Для изолированного профиля сохраните также параметры изоляции. Не выдавайте повторно `token`.

```powershell
if (!(Test-Path -LiteralPath "$a\data\agent.json" -PathType Leaf)) { throw 'missing identity' }
$env:PATH = "$(Split-Path $worker);$env:PATH"
& $worker --server $url --data-dir "$a\data" --ca "$a\data\cert.pem"
if ($LASTEXITCODE -ne 0) { throw 'agent stopped' }
```

```bash
set -euo pipefail
test -f "$a/data/agent.json"
export PATH="$(dirname "$worker"):$PATH"
"$worker" --server "$url" --data-dir "$a/data" --ca "$a/data/cert.pem"
```

В течение 30 секунд проверьте `queue`, `agent ID status` с ролью admin и `status RUN_ID` с ролью operator. Должен быть прежний ID с `online=true`, без второго исполнителя, и прежняя успешная попытка. При несовпадении остановитесь до `resume`. Верните в работу только тех, кого вывели сами, по [регламенту](administration.md). Убедитесь в `draining=false`. Только при явном разрешении запустите **Проверку задания** повторно. При аварийном завершении сначала сверьте незавершённые попытки и очередь.
