# Передача: Antigravity, кэш и расход токенов

**Дата:** 2026-12-04  
**Ветка:** `feat/antigravity-combined`  
**Кодовый коммит:** `a6cd5dd4c antigravity: bind requests to a stable session id for backend cache affinity`

## Что сделано

Исправлена привязка запросов Antigravity к стабильному `session_id`.

До исправления `VertexGenerateContentRequest.session_id` заполнялся только из `resume_session_id`. Обычные запросы не получали идентификатор сессии, так как runtime не посылал `StreamEvent::SessionId`, а приложение, соответственно, не передавало его обратно. В логах за 2026-12-02 у всех 307 canonical-входов Antigravity было `session_id_present=false`.

Изменения в `crates/jcode-provider-antigravity-runtime`:

- `AntigravityProvider` хранит стабильный UUID как fallback `session_id`.
- `set_session_id()` сохраняет непустой id сессии Jcode.
- Каждый запрос передаёт `resume_session_id`, если он есть, иначе сохранённый стабильный id.
- `complete()` публикует `StreamEvent::SessionId`.
- Клоны и fork разделяют один `session_id`.
- Добавлены регрессионные тесты для привязки id и его сериализации в запрос.

Это должно устранить часть необъяснимых холодных чтений кэша из-за потери affinity между запросами. Не следует обещать фиксированный процент экономии без повторного замера после накопления рабочих сессий.

## Проверка изменений

Успешно выполнено:

```text
cargo test -p jcode-provider-antigravity-runtime
# 45 passed

cargo build --profile selfdev -p jcode-provider-antigravity-runtime
cargo clippy -p jcode-provider-antigravity-runtime --profile selfdev
```

Также выполнен изолированный runtime-запрос через новую selfdev-сборку. Ответ был получен, а в логе canonical input зафиксировано `session_id_present=true`.

Активный selfdev-бинарник указывает на `~/.jcode/builds/versions/a6cd5dd4c/jcode`.

## Результаты расследования кэша

Кэш Antigravity работает, но у него заметно хуже хвост повторно обрабатываемого контекста, чем у сравниваемого Gemini через OpenCode.

Данные логов за 2026-12-02:

- Сессия `tulip`: 223 вызова Antigravity, 37,528,619 input tokens, 36,273,461 cache-read tokens, около 96.7% чтений из кэша.
- Сессия `hibiscus`: 64 вызова Antigravity, 18,844,573 input tokens, 18,413,890 cache-read tokens, около 97.7% чтений из кэша.
- В steady state Antigravity оставлял примерно 2,859 непокрытых кэшем tokens на вызов, тогда как сравнение с OpenCode Gemini давало примерно 1,409-1,441. Это около 2x больше повторной обработки на ход.
- Медианный tail Antigravity был 2,049 tokens, средний около 1,657. У OpenCode tail был около 560.
- Повторяющийся tail в 2,049 при маленьком предыдущем delta выглядит как поведение backend с блоком примерно 2,048 tokens. В `kv_cache_monitor.rs` уже есть допуск `GEMINI_MIN_MISSED_TOKENS = 3072` для такого шума Gemini/Antigravity.

Были и настоящие крупные cache miss: 5.7k, 6.9k, 13k, 27.6k и отдельные нулевые cache read. Часть ожидаема при compaction или перезапуске сессии. Часть, в том числе нулевое чтение на неизменном префиксе в середине хода, была совместима с потерей backend affinity. Именно для этого добавлен стабильный `session_id`.

Отдельно: при переключении с другого провайдера на Antigravity один раз был холодный вход примерно на 250k tokens. Это ожидаемый межпровайдерный cold start, а не дефект session affinity.

## Почему быстро расходуется квота

На момент расследования в `~/.config/jcode/antigravity_models_cache.json` у Gemini 4/3-моделей оставалось `remaining_fraction_milli: 15`, при том что Claude-модели были на `1000`. Это согласуется с почти исчерпанной общей Gemini-квотой Antigravity.

Наиболее вероятные причины:

1. Каждый агентный ход повторно отправляет большой базовый контекст инструментов. В логах оценка префикса была около 8,152 tokens, из них около 7,672 приходилось на tool/schema prompt.
2. У Antigravity больше кэш-хвост, чем у сравниваемого Gemini, примерно на 1.1k повторно обрабатываемых tokens на steady-state запрос.
3. Все недавние запросы включают thoughts. В учёте выходных tokens провайдера объединяются обычные candidate tokens и thought tokens.
4. Для модели без суффикса усилия, например `gemini-4-hydrogen-sonar`, код отправляет `thinking_budget: -1`, то есть dynamic/unbounded thinking. Это потенциально существенно дороже явных вариантов `-low`, `-medium`, `-high`.
5. Compaction и смена провайдера порождают неизбежные холодные запросы с большим контекстом.

Официальная документация Antigravity говорит, что Gemini-квота разделяется между моделями группы и расход зависит от объёма работы агента. Однако прямого подтверждения, что cache-read tokens тарифицируются точно так же, как cold input, не получено. Это пока гипотеза, а не установленный факт.

## Рекомендуемые следующие шаги

1. После нескольких реальных рабочих сессий повторно собрать cache-hit/tail статистику и сравнить с 2026-12-02. Проверить, исчезли ли mid-turn zero-read при неизменном префиксе.
2. Сделать контролируемый эксперимент: снять usage/quota Antigravity непосредственно до и после одного фиксированного запроса с известным cache read, чтобы выяснить реальную стоимость cache-read tokens.
3. Рассмотреть явный выбор reasoning effort для `hydrogen-sonar`, например `-low` или `-medium`, вместо неограниченного dynamic budget. Не менять поведение без продуктового решения.
4. Добавить в `/usage` или аналогичную диагностику отдельный показ thought tokens, чтобы отличать рассуждения модели от видимого вывода.
5. При сравнении с обычным Gemini нормализовать backend и тип авторизации: Gemini Developer API и Antigravity могут использовать разные квоты и маршруты, поэтому простое сравнение не является apples-to-apples.

## Состояние git

До добавления этого файла рабочее дерево было чистым, а ветка была на один коммит впереди `fork/feat/antigravity-combined`: это кодовый коммит `a6cd5dd4c`. Этот файл следует закоммитить отдельным документационным коммитом и запушить вместе с ним.
