# Обслуживание и обновление с 1.3.1 на 1.4.0

Обычная установка и обновление рассчитаны на автономные каталоги. Для [пилота PSina](../integrations/psina.md) используйте отдельную копию. После привязки не применяйте штатные update, rollback или восстановление поверх этого каталога.

При переходе на 1.4.0 прочитайте [границы отката M9](../uba.md#отключение-и-откат).
После первой постановки ускоренного задания в очередь одного переключения
исполняемых файлов на 1.2.2 недостаточно.

Определите [полномочия](security.md), узлы и согласованный интервал простоя. Не запускайте обновление при неизвестном состоянии активной попытки или отправки. Проверьте происхождение [распакованного пакета](deployment.md), совпадение ОС, архитектуры и ключа с установкой. Кандидат, подписанный тестовым ключом, подходит только для одноразового стенда с тем же ключом.

Варианты работ различаются порядком остановки.

* **Один исполнитель** при совместимом протоколе. Сервер и второй исполнитель остаются в работе. Пройдите раздел о паузе, смените версию только в `$a`, затем выполните проверку подключения и возврат в пул.
* **Общее окно**. Закройте приём заданий, расписания и вебхуки, согласуйте запрет ручных запусков. Проверьте очередь, дождитесь завершения всех попыток и отправок. Остановите `watch`, исполнителей и сервер, включая автозапуск. Убедитесь, что процессов больше нет. Сохраните [согласованную копию](disaster-recovery.md) всех ролей. Обновляйте по одному корню в порядке `$s`, `$a` каждого узла, `$p` при наличии. Запустите сначала проверенный сервер, затем исполнителей. До возвращения издателя [сверьте операции и журнал](extensions.md). Обычная проверка заканчивается без отправки.

Используйте [параметры установки](deployment.md). Выполняйте блоки по одному. В Bash используйте отдельный скрипт с `set -euo pipefail`. Для разбора JSON ниже нужен `jq`, при его отсутствии сверяйте поля вручную. Не запускайте агент и сервер от имени владельца контрольного клиента лишь ради доступа к его токену.

## Пауза одного исполнителя

На доверенной машине владельца укажите `$adminClient` с `cert.pem` и `admin.token`. Сверьте полный `$agentId` по `queue.agents[].id`, меткам и согласованной записи об узле. Если исполнитель уже на обслуживании, установите, кто и почему его приостановил. Самостоятельно чужую паузу не снимайте.

```powershell
$ErrorActionPreference = 'Stop'
$ctl = @('--server',$url,'--data-dir',$adminClient,'--role','admin','--json')
& $ci @ctl queue
if ($LASTEXITCODE -ne 0) { throw 'queue' }
& $ci @ctl agent $agentId status
if ($LASTEXITCODE -ne 0) { throw 'status' }
```

```bash
set -euo pipefail
ctl=(--server "$url" --data-dir "$adminClient" --role admin --json)
"$ci" "${ctl[@]}" queue
"$ci" "${ctl[@]}" agent "$agentId" status
```

До первой паузы требуются `online=true`, `revoked=false` и правильный ID. Однократно вызовите `drain`. После перерыва начните с `status`. В каждом ответе проверяйте ID. Активные `run_id` и `attempt_id` должны завершиться штатно. Пока `ready_to_stop=false`, останавливать процесс нельзя. Во время приёмки на двух узлах убедитесь через `status RUN_ID`, что другое разрешённое задание выполнил второй ID, а первое завершилось на прежнем ID.

```powershell
& $ci @ctl agent $agentId drain
if ($LASTEXITCODE -ne 0) { throw 'inspect status' }
& $ci @ctl agent $agentId status
if ($LASTEXITCODE -ne 0) { throw 'status' }
```

```bash
"$ci" "${ctl[@]}" agent "$agentId" drain
"$ci" "${ctl[@]}" agent "$agentId" status
```

Повторяйте **только** запрос статуса раз в 5 секунд до 120 секунд. При обрыве связи или превышении срока оставьте паузу, проверьте попытку и сообщите владельцу. При `online=true`, `draining=true`, `ready_to_stop=true` выключите автозапуск и штатно остановите выбранный процесс на узле. Сверьте его отсутствие и `online=false`. Защитите копию `$a/data` вместе с регистрацией и конфигурацией. Не запускайте её параллельно.

## Смена версии в одном корне

Задайте `$root` и имя программы `$exe` по таблице на соответствующем узле. Используйте `smelter-setup` из проверенного пакета 1.4.0. Сверьте SHA-256 по [инструкции установки](deployment.md) до запуска. Корневой установщик сохраняет свою исходную версию. Установщики до 1.4.0 могут выбрать несовместимый сервер. Записывайте результаты `path` до и после в закрытый протокол. Для каждой роли независимо проверьте состояние.

| Роль | Корень | Программа | Переменная после проверки |
|---|---|---|---|
| Сервер | `$s` | `smelter` | `$ci` |
| Исполнитель | `$a` | `smelter-agent` | `$worker` |
| Издатель | `$p` | `smelter` | `$pub` |

```powershell
$ErrorActionPreference = 'Stop'
$root = $a
$exe = 'smelter-agent'
$installed = Join-Path $pkg 'smelter-setup.exe'
function Get-SmelterProgram {
    $file = & $installed path $root
    if ($LASTEXITCODE -ne 0 -or !$file) { throw 'path' }
    $version = & $file --version
    if ($LASTEXITCODE -ne 0) { throw 'version' }
    [pscustomobject]@{File=$file; Version=$version}
}
$before = Get-SmelterProgram
$before
```

```bash
set -euo pipefail
root="$a"
exe=smelter-agent
installed="$pkg/smelter-setup"
before=$("$installed" path "$root")
version=$("$before" --version)
printf '%s\n' "$before" "$version"
```

Если уже выбрана правильная 1.4.0, пропустите запись и проверьте запуск. При иной исходной версии, неожиданном пути, несовпадении роли либо неизвестном состоянии предыдущей операции остановитесь. Только для проверенной остановленной 1.3.1 выполните следующий блок.

```powershell
if ($before.Version -ne "$exe 1.3.1") { throw 'baseline' }
& $installed update $root --package $pkg
if ($LASTEXITCODE -ne 0) { throw 'inspect active version' }
$after = Get-SmelterProgram
if ($after.File -eq $before.File -or $after.Version -ne "$exe 1.4.0") { throw 'verify' }
$after
```

```bash
test "$version" = "$exe 1.3.1"
"$installed" update "$root" --package "$pkg"
after=$("$installed" path "$root")
test "$after" != "$before"
test "$("$after" --version)" = "$exe 1.4.0"
printf '%s\n' "$after"
```

Обновите соответствующую переменную из таблицы по `path` даже в ранее открытых терминалах. Для исполнителя проверьте также `path ROOT --game` и версию `smelter-game 1.4.0`. Поставьте новый каталог двоичных файлов первым в PATH процесса. Проверьте сохранность `data`, пути автозапуска, учётную запись и метки.

## Проверка и возврат в пул

Следуйте [повторному запуску](deployment.md) с прежними данными. Не выполняйте `init` или новую регистрацию. Для сервера проверьте доступность API, историю и проекты. Для каждого исполнителя повторите `agent ID status` в течение 120 секунд. После `drain` должны совпасть ID, `online=true`, `revoked=false`, `draining=true` и `ready_to_stop=true`. Иначе не снимайте паузу. При обычном общем обновлении без паузы пропустите `resume`.

```powershell
& $ci @ctl agent $agentId resume
if ($LASTEXITCODE -ne 0) { throw 'inspect status' }
& $ci @ctl agent $agentId status
if ($LASTEXITCODE -ne 0) { throw 'status' }
```

```bash
"$ci" "${ctl[@]}" agent "$agentId" resume
"$ci" "${ctl[@]}" agent "$agentId" status
```

После `online=true` и `draining=false` сделайте одну согласованную пробу. Для отдельного стенда заранее [зарегистрируйте проект](projects.md) `probe_a` без публикации с таким файлом. На одном исполнителе с Node.js сохраните при обоих запусках уникальную метку `--label probe_a`. Для действующего узла используйте согласованную уникальную метку из очереди.

```yaml
version: 1
jobs:
  probe:
    requires:
      labels: [probe_a]
    command: ["node", "--version"]
```

В отдельном терминале оператора `$client` содержит только сертификат и `operator.token`.

```powershell
$api = @('--server',$url,'--data-dir',$client,'--role','operator','--json')
$plan = & $ci @api start probe_a | ConvertFrom-Json
if ($LASTEXITCODE -ne 0 -or !$plan.pipeline_id -or !$plan.runs[0].run_id) { throw 'inspect history' }
& $ci @api wait $plan.pipeline_id --pipeline --timeout-secs 120
if ($LASTEXITCODE -ne 0) { throw 'inspect attempts' }
$run = & $ci @api status $plan.runs[0].run_id | ConvertFrom-Json
if ($LASTEXITCODE -ne 0 -or $run.status -ne 'succeeded' -or $run.agent_id -ne $agentId) { throw 'probe' }
```

```bash
set -euo pipefail
api=(--server "$url" --data-dir "$client" --role operator --json)
plan=$("$ci" "${api[@]}" start probe_a)
pipelineId=$(jq -er .pipeline_id <<<"$plan")
runId=$(jq -er '.runs[0].run_id' <<<"$plan")
"$ci" "${api[@]}" wait "$pipelineId" --pipeline --timeout-secs 120
"$ci" "${api[@]}" status "$runId" | jq -e --arg id "$agentId" '.status=="succeeded" and .agent_id==$id'
```

Проверьте всю цепочку попыток при повторе. Успех на другом ID не подтверждает работоспособность обновлённого узла. При таймауте или потере ответа переходите к [наблюдению](monitoring.md). После успешной проверки прежних планов согласуйте возврат нагрузки, автозапуска и интеграций.

## Прерывание и откат

Если сервер принял хотя бы одно задание с ускорителем, остановитесь перед переключением сервера. Для возврата к 1.2.2 [восстановите копию до перехода на схему 10](../uba.md#отключение-и-откат). Откат 1.4.0 → 1.3.1 допустим на схемах 9 и 10. Установщик 1.4.0 сверяет фактическую схему остановленного сервера с целевой версией под блокировкой, включая ещё не перенесённые в БД страницы WAL. При отказе проверьте `doctor --json` и поле `schema` проверки `database`. Не запускайте старый установщик в обход ошибки.

При ошибке подписи или хеша старая версия остаётся активной. Не меняйте ключ. После любой ошибки или прерывания заново вызовите `path` и `--version` по блоку проверки. Сравните с сохранённым путём и версией. Если активна ожидаемая новая сборка, переходите к проверке запуска. Если сохранена старая, оставьте её до выяснения причины. Если проверка не прошла, сохраните данные, состояние установки и диагностический код. Не редактируйте `installation.json` и каталоги версий, не запускайте бинарники в обход проверки. При частичном обновлении общего стенда оставьте нагрузку закрытой.

Для согласованного возврата убедитесь, что активна 1.4.0, а `previous` в `installation.json` соответствует зафиксированной 1.3.1. Снова остановите роль по выбранному порядку. Выполните **один** вызов на корень.

```powershell
& $installed rollback $root
if ($LASTEXITCODE -ne 0) { throw 'inspect active version' }
$back = Get-SmelterProgram
if ($back.File -ne $before.File -or $back.Version -ne "$exe 1.3.1") { throw 'rollback' }
```

```bash
"$installed" rollback "$root"
back=$("$installed" path "$root")
test "$back" = "$before"
test "$("$back" --version)" = "$exe 1.3.1"
```

Повторите проверки программ, данных и пробного запуска для 1.3.1. После обрыва снова прочитайте активный путь. Повторный `rollback` переключает версии обратно, а `update` требует более высокой версии и номера сборки даже после отката. При неясном результате не повторяйте ни одну из этих операций.

Откат меняет программы, состояние данных остаётся прежним. Для возврата к 1.1.1 после использования профилей M8 нужна согласованная копия до записи новых профилей, планов или операций, отзыв очереди и сверка фактических отправок. См. [совместимость](../extensions/compatibility.md), [порядок восстановления](disaster-recovery.md) и [ограничения установщика](../install.md#обновление-и-откат).
