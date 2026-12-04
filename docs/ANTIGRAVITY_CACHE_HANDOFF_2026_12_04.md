# Передача: Antigravity, кэш и расход токенов

**Дата:** 2026-12-04  
**Ветка:** `feat/antigravity-combined`  
**Базовый коммит:** `a6cd5dd4c antigravity: bind requests to a stable session id for backend cache affinity`

## Что сделано ранее (`a6cd5dd4c`)

Исправлена привязка запросов Antigravity к стабильному `session_id`.

До исправления `VertexGenerateContentRequest.session_id` заполнялся только из `resume_session_id`. Обычные запросы не получали идентификатор сессии, так как runtime не посылал `StreamEvent::SessionId`, а приложение, соответственно, не передавало его обратно. В логах за 2026-12-02 у всех 307 canonical-входов Antigravity было `session_id_present=false`.

Изменения в `crates/jcode-provider-antigravity-runtime`:

- `AntigravityProvider` хранит стабильный UUID как fallback `session_id`.
- `set_session_id()` сохраняет непустой id сессии Jcode.
- Каждый запрос передаёт `resume_session_id`, если он есть, иначе сохранённый стабильный id.
- `complete()` публикует `StreamEvent::SessionId`.
- Добавлены регрессионные тесты для привязки id и его сериализации в запрос.

## Продолжение исправлений (2026-12-04)

В ходе ревизии цепочки кэш-аффинности, настроек рассуждений и телеметрии токенов найдены и устранены дополнительные дефекты:

1. **Изоляция `session_id` и состояния провайдеров при `fork()`:**
   - В `AntigravityProvider::fork()` ранее клонировался `Arc<RwLock<String>>` для `session_id`. При форке от шаблона в shared-server вызов `set_session_id` у новой или восстановленной сессии перезаписывал `session_id` у всех соседних сессий, разделявших этот `Arc`. Теперь `fork()` копирует текущий `session_id` в независимый `RwLock`: sidecar/compaction вызовы внутри той же сессии сохраняют её шард, а соседние сессии при перепривязке изолированы друг от друга.
   - В `MultiProvider::fork()` слоты `antigravity`, `gemini` и `copilot_api` ранее копировались через `Arc::clone` вместо `provider.fork()`, из-за чего параллельные сессии делили один экземпляр провайдера (`model`, `swarm_mode`, `session_id`, `reasoning_effort`). Переведено на `provider.fork()`.
   - В `GeminiProvider` добавлена поддержка `set_session_id()` с независимым `RwLock` при `fork()`, чтобы Code Assist запросы также привязывались к стабильному ID сессии Jcode и не теряли шард после compaction (`provider_session_id = None`).
   - В `CopilotApiProvider::fork()` изолированы изменяемые поля (`reasoning_effort`, `premium_mode`, `user_turn_count`).

2. **Поддержка `-xhigh` в `thinkingConfig` и корректный фоллбек (`jcode-provider-gemini`):**
   - `explicit_gemini_thinking_level()` распознавал только `-minimal`, `-low`, `-medium`, `-high`. Модели `gemini-4-neon-xhigh` и `gemini-4-hydrogen-xhigh` проваливались в ветку `thinking_budget: -1` (устаревший параметр динамического бюджета вместо `thinkingLevel: "XHIGH"`). Добавлен маппинг `-xhigh` -> `"XHIGH"`.
   - Исправлен `GeminiThinkingRequestMode::downgrade_for_error`: реальные ошибки бэкенда вида `Invalid JSON payload received at 'generation_config.thinking_config.thinking_level'` содержат подстроку `thinking_config` в JSON-пути и ранее сразу отключали thoughts (`Disabled`) вместо мягкого перехода на `IncludeThoughtsOnly`.

3. **Отдельный учёт и показ `thoughts` токенов Antigravity в `/usage`:**
   - В `provider_activity_oauth` добавлен локальный учёт OAuth-вызовов Antigravity (`antigravity_oauth_usage.json`), фиксирующий `input`, `output`, `cached` (`cachedContentTokenCount`) и отдельно `thoughts` (`thoughtsTokenCount`) на транспортном уровне `AntigravityProvider`.
   - Карточка `/usage antigravity` (и CLI `jcode usage`) теперь показывает дневную и суммарную статистику токенов (`Input`, `Cached`, `Output`, `Thoughts`), позволяя видеть реальную долю рассуждений модели отдельно от общего вывода.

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

## Оставшиеся следующие шаги

1. После нескольких реальных рабочих сессий повторно собрать cache-hit/tail статистику и сравнить с 2026-12-02. Проверить, исчезли ли mid-turn zero-read при неизменном префиксе.
2. Сделать контролируемый эксперимент: снять usage/quota Antigravity непосредственно до и после одного фиксированного запроса с известным cache read, чтобы выяснить реальную стоимость cache-read tokens.
3. Рассмотреть явный выбор reasoning effort для моделей без суффикса усилия (например, legacy `hydrogen-sonar`), вместо неограниченного dynamic budget (`thinking_budget: -1`). Не менять поведение без продуктового решения.
4. При сравнении с обычным Gemini нормализовать backend и тип авторизации: Gemini Developer API и Antigravity используют разные квоты и маршруты, поэтому простое сравнение не является apples-to-apples.
