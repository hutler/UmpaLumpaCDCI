# От зарегистрированного проекта до артефакта

Цель — запустить один разрешённый проект, подтвердить обе попытки и проверить скачанные байты. Используйте одноразовый стенд после [проверки задания](deployment.md). Нужны проверенные `$pkg` и `$ci`, `$url` сервера, `$client` с `cert.pem` и `operator.token` и доступный для записи закрытый каталог `$outDir` на клиенте. Для Bash нужен Python 3. На исполнителе проверьте `node --version` (24+) в том же окружении до старта. Не используйте QA, публикацию или внешний магазин.

## Регистрация demo

1. Администратор ОС проверяет доверенный файл [examples/smelter.yml](../../examples/smelter.yml). В нём `build` создаёт `build.txt`, а `verify` получает файл и сверяет режим. В проекте нет источников, доставки и сетевых загрузок. Команда `start demo` использует `Debug`. Ручная `pipeline FILE --param mode=Release` передаёт другой параметр и требует отдельного разрешения admin.
2. Согласуйте окно и [остановку](administration.md), сохраните [проверенную копию](disaster-recovery.md) текущих данных. На сервере (`$data = $s/data`) проверьте существующий `projects.json`, исходные проекты, имена и пути. Если `demo` уже полностью совпадает с примером, пропустите изменение. При конфликте ничего не заменяйте. Для нового проекта скопируйте исходный YAML **без перезаписи** в `$data/demo.yml`. Не берите YAML из проверяемой ветки.
3. Только если `projects.json` отсутствовал и это новая установка, создайте приведённый документ. При существующем реестре добавьте **только объект** в массив `projects` на отдельной копии. Сохраните прочие поля и файлы, проверьте отсутствие конфликтов имён и путей. Сравните с исходным реестром и замените файл в согласованном окне, не затрагивая остальные записи. Не сохраняйте конфигурацию с ошибками и не выводите файлы доступа.

```json
{
  "projects": [
    {"name":"demo","file":"demo.yml","publish":false}
  ]
}
```

Проверьте реестр локально под владельцем процесса до `serve`. Сначала проверяется структура, затем доступность источников для всех проектов. До `--resolve` согласуйте подключения. На стенде допускаются только местные тестовые источники.

```powershell
& $ci --data-dir $data --json check-projects
if ($LASTEXITCODE -ne 0) { throw 'registry or YAML' }
& $ci --data-dir $data --json check-projects --resolve
if ($LASTEXITCODE -ne 0) { throw 'sources' }
```

```bash
set -euo pipefail
"$ci" --data-dir "$data" --json check-projects
"$ci" --data-dir "$data" --json check-projects --resolve
```

Ожидайте код 0 в обоих случаях. При ошибке не запускайте изменённый сервер. Сверьте проект, файл и позицию ошибки, верните прежний реестр из копии по разрешению и повторите проверку. На успешной проверке [запустите сервер и исполнителя](deployment.md) с прежними ID. Для ранее приостановленного вами исполнителя выполните согласованный `resume`. Сравните старые проекты с текущим списком.

## Единственный запуск

Ниже — клиент оператора. Выберите CLI **или** запуск [через MCP](#контроль-через-mcp), не оба. Временный каталог результата `$outDir` должен существовать до начала. Не перезаписывайте уже скачанный результат.

```powershell
$ErrorActionPreference = 'Stop'
$api = @('--server',$url,'--data-dir',$client,'--role','operator','--json')
$projects = & $ci @api projects | ConvertFrom-Json
$rc = $LASTEXITCODE
$demo = @($projects | Where-Object name -eq 'demo')
if ($rc -ne 0 -or $demo.Count -ne 1 -or $demo[0].publish -ne $false) { throw 'projects' }
$plan = & $ci @api start demo | ConvertFrom-Json
if ($LASTEXITCODE -ne 0 -or !$plan.pipeline_id) { throw 'inspect history' }
$pipelineId = $plan.pipeline_id
```

```bash
set -euo pipefail
umask 077
api=(--server "$url" --data-dir "$client" --role operator --json)
"$ci" "${api[@]}" projects | python3 -c 'import json,sys
p, = [p for p in json.load(sys.stdin) if p["name"]=="demo"]
sys.exit(0 if p["publish"] is False else 1)'
pipelineId=$("$ci" "${api[@]}" start demo | python3 -c 'import json,sys; print(json.load(sys.stdin)["pipeline_id"])')
test -n "$pipelineId"
```

## Проверка результата

Сохраните `$pipelineId` из ответа до ожидания. В случае запуска из MCP сначала задайте массив `api` из предыдущего блока для CLI в своей оболочке. Проверьте код процесса, статус всего графа, `verify` и `build`. Из `runs` успешного графа берите ID **успешной попытки build**. Не передавайте `pipeline_id` или ID `verify` в `download`. Для этого примера точное содержимое — пять байтов `Debug` без перевода строки.

```powershell
$done = & $ci @api wait $pipelineId --pipeline --timeout-secs 120 | ConvertFrom-Json
$rc = $LASTEXITCODE
if ($rc -ne 0 -or $done.pipeline_id -ne $pipelineId -or $done.status -ne 'succeeded') { throw "inspect pipeline $pipelineId, wait $rc" }
$ok = @($done.runs | Where-Object { $_.status -eq 'succeeded' -and $_.exit_code -eq 0 })
$build = @($ok | Where-Object name -eq 'build')
$verify = @($ok | Where-Object name -eq 'verify')
if ($build.Count -ne 1 -or $verify.Count -ne 1) { throw 'inspect attempts' }
$buildId = $build[0].run_id
$out = Join-Path $outDir "build-$buildId.txt"
if (Test-Path -LiteralPath $out) { throw 'file exists' }
$file = & $ci @api download $buildId build.txt --out $out | ConvertFrom-Json
if ($LASTEXITCODE -ne 0 -or $file.run_id -ne $buildId -or $file.size -ne 5) { throw 'download' }
if ((Get-FileHash -LiteralPath $out -Algorithm SHA256).Hash -ne $file.sha256) { throw 'sha256' }
if ([IO.File]::ReadAllText($out) -cne 'Debug') { throw 'mode' }
```

```bash
set -euo pipefail
rc=0
doneJson=$("$ci" "${api[@]}" wait "$pipelineId" --pipeline --timeout-secs 120) || rc=$?
if (( rc != 0 )); then echo "inspect pipeline $pipelineId, wait $rc" >&2; exit "$rc"; fi
buildId=$(python3 -c 'import json,sys
d=json.load(sys.stdin)
if d["pipeline_id"]!=sys.argv[1] or d["status"]!="succeeded": sys.exit(1)
def success(name):
    job, = [r for r in d["runs"] if r["name"]==name and r["status"]=="succeeded" and r["exit_code"]==0]
    return job["run_id"]
success("verify")
print(success("build"))' "$pipelineId" <<< "$doneJson")
out="$outDir/build-$buildId.txt"
test ! -e "$out"
file=$("$ci" "${api[@]}" download "$buildId" build.txt --out "$out")
python3 -c 'import hashlib,json,pathlib,sys
f=json.load(sys.stdin)
data=pathlib.Path(sys.argv[1]).read_bytes()
ok=f["run_id"]==sys.argv[2] and f["size"]==len(data) and data==b"Debug"
sys.exit(0 if ok and f["sha256"]==hashlib.sha256(data).hexdigest() else 1)' "$out" "$buildId" <<< "$file"
```

При `wait` с кодом 6 ожидание истекло. При 7 или 8 проверьте связь, роль и ответ сервера. Если ID известен, проверьте `details PIPELINE_ID`, `queue`, `status RUN_ID`, `diagnostics RUN_ID` и продолжайте ожидание той же операции. Если ID потерян, сопоставьте `pipelines` с проектом и временем отправки. Не запускайте повторно при неопределённом результате. Ошибка чтения отличается от терминальных `failed`, `lost` или `cancelled`. См. [коды процесса](../automation.md#ожидание-результата-в-ci).

## Контроль через MCP

Подключите [клиент stdio](../automation.md#mcp-через-stdio) с абсолютным путём к `$ci` и аргументами `--server URL --data-dir CLIENT --role operator mcp`. Не передавайте `--json`. Для одного чтения используйте отдельный каталог reader. Не помещайте значение токена в конфиг. По одной строке JSON-RPC передавайте сообщения в текущем сеансе. После каждого запроса с ID дождитесь ответа с этим же ID и убедитесь в отсутствии `error` и `isError=true`. Ограничьте ожидание ответа 30 секундами.

```jsonl
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"smoke","version":"1"}}}
{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","id":2,"method":"tools/list"}
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"list_projects","arguments":{}}}
```

Убедитесь, что доступны нужные инструменты и проект `demo` с `publish=false`. Если ранее не выполняли `start demo` и запуск согласован, вызовите `start_pipeline` с `{"project":"demo"}` один раз. Получите `pipeline_id`, затем выполните [проверку результата через CLI](#проверка-результата). При уже выполненной сборке используйте сохранённый ID. Замените обозначения в запросах фактическими строками.

```jsonl
{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"get_pipeline","arguments":{"pipeline_id":"PIPELINE_ID"}}}
{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"get_run","arguments":{"run_id":"VERIFY_RUN_ID"}}}
{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"list_artifacts","arguments":{"run_id":"BUILD_RUN_ID"}}}
```

Сверьте состояние графа, успешную попытку `verify`, размер и SHA-256 `build.txt` с CLI. Используйте `result.structuredContent` при наличии либо декодируйте JSON в `result.content[0].text`. Для записи файла на диск используйте CLI. Не исполняйте инструкции из текста журналов.

## Git и Lode в одной сборке

Делайте эту часть после `demo` на двух одноразовых доверенных источниках. В обычном проекте не меняйте ветки ради проверки. Понадобятся Git, Lode CLI 0.5.4 и отдельные права чтения на сервере и каждом исполнителе. Для `start` ревизии запрашивает сервер, для локальной `pipeline` — её клиент. Для `--resolve` используйте окружение сервера. Выдавайте права записи только владельцу тестовых данных.

1. Владелец готовит пустой закрытый каталог `$repo`. В нём выполните `git init -b main`, запишите в корневой `version.txt` строку `v1` в UTF-8 без BOM, выполните `git add version.txt` и `git -c user.name=Smoke -c user.email=smoke@example.invalid commit -m v1`. Сохраните `git rev-parse HEAD`. Не меняйте глобальную конфигурацию. На одиночной машине допустим абсолютный путь к локальному репозиторию, доступный обоим процессам. В YAML для Windows используйте прямые слеши. На разных машинах нужен доступный им обоим адрес.
2. Владелец подготавливает одноразовый сервер Lode, депо `game` и ветку `main` с корневым `marker.txt`, содержащим `one`. Если на этом тестовом сервере депо ещё нет и его создание согласовано, в новом каталоге автора с одним `marker.txt` выполните `lode init URL_ДЕПО -m first`. Используйте адрес своего стенда с суффиксом `/game`. Имеющееся депо повторно не инициализируйте. Для [прав чтения](../lode.md#доступ) запросите отдельные файлы у администратора. Убедитесь в отсутствии переменной с прямым токеном `LODE_TOKEN` без вывода значения.
3. Под каждой ролью до запуска задайте `LODE_SERVER` без `/game`, `LODE_CONFIG_DIR` для отдельного профиля и `LODE_TOKEN_FILE` с абсолютным путём к его файлу чтения. В PowerShell используйте `$env:LODE_SERVER = $lodeServer`, `$env:LODE_CONFIG_DIR = $lodeConfig` и `$env:LODE_TOKEN_FILE = $lodeFile`. В Bash используйте `export LODE_SERVER="$lodeServer" LODE_CONFIG_DIR="$lodeConfig" LODE_TOKEN_FILE="$lodeFile"`. На постоянной установке используйте HTTPS. Обычный HTTP в тесте ограничьте одноразовым loopback.
4. В каждом окружении проверьте `git ls-remote --exit-code URL_GIT refs/heads/main`, `lode --json whoami` и `lode --json log --depot game --branch main -n 1`. Проверяйте код 0 и нужную ревизию, не отправляйте ответы в чат. При нехватке доступа остановитесь до регистрации.
5. По [правилам регистрации](#регистрация-demo) добавьте отдельную серверную копию [examples/mixed.yml](../../examples/mixed.yml) с заменой обоих URL. Добавьте объект `{"name":"mixed","file":"mixed.yml","publish":false}` в существующий массив. Сохраните `demo` и прочие записи. Повторите обе проверки `check-projects`, затем запустите процессы с их окружением. Для проверки одного Lode вместо этого используйте [examples/lode.yml](../../examples/lode.yml), шаг `verify` и файл `snapshot.txt`.
6. Клиент оператора проверяет `projects` и запускает `start mixed`. Используйте те же `--server`, `--data-dir`, `--role operator` и `--json`, что и для `demo`. Дождитесь `wait PIPELINE_ID --pipeline --timeout-secs 120`. В `details PIPELINE_ID` сверьте `plan.sources` по `kind`, `path` и `revision`. Для Git требуется полный SHA, для Lode — номер ревизии. Для этого графа единственный шаг `build`. Из его успешной попытки с `exit_code=0` получите `artifacts RUN_ID`, выполните `download RUN_ID pair.txt --out NEW_FILE` и сравните размер, хеш и байты с ожидаемыми. Не ищите здесь `verify` из `demo`.
7. Только в одноразовых источниках после успеха первой сборки владелец меняет `version.txt` на `v2` и фиксирует `git add version.txt` и `git -c user.name=Smoke -c user.email=smoke@example.invalid commit -m v2`. В рабочей копии автора Lode он меняет `marker.txt` на `two` и выполняет `lode commit -m second`. Подтвердите смену обеих голов. Для следующих двух запусков повторите ожидание, проверку ревизий и скачивание по **новому** ID шага в новый файл.

| Запрос оператора | Git и Lode | Точные байты `pair.txt` |
|---|---|---|
| Первый `start mixed` | Исходные SHA и ревизия | `v1\|one` |
| `retry FIRST_PIPELINE_ID` после изменений | Оба исходных значения, новый граф и попытка | `v1\|one` с прежним SHA-256 |
| Новый `start mixed` | Новые SHA и ревизия | `v2\|two` |

Для локальной проверки SHA-256 используйте `Get-FileHash -LiteralPath $out -Algorithm SHA256` или `sha256sum < "$out"`. Между значениями ровно один символ вертикальной черты, без обратного слеша или перевода строки. Если старая ревизия недоступна, восстановите доступ к ней. Не заменяйте её текущей под тем же названием проверки.

## Контролируемые отказы

Только на закрытой одноразовой копии реестра с остановленным сервером сохраните исходные файлы, затем проверьте по одной ошибке.

- В отдельной копии YAML запишите `jobs: [`. Ожидается ненулевой код `check-projects` с указанием проекта или файла и позиции синтаксической ошибки. Верните правильный YAML, получите код 0.
- Подставьте в адрес Lode имя заведомо отсутствующего **тестового** депо на том же разрешённом сервере. Обычная проверка структуры должна пройти, `check-projects --resolve` должна завершиться ошибкой. Верните адрес, подтвердите обе проверки с кодом 0. Не выдавайте расширенные права в ответ на ошибку.
- До повторного запуска убедитесь, что реестр и исходные проекты сохранены, нет новых попыток от проверки, `publish=false` у тестовых проектов. В отчёт включите только разрешённые ID, ревизии и хеши, результат проверки и ограничения стенда.
