# Обновление Windows x64

База `origin/main` — `4a46babbc7a306f7f5c7bec0529366d21ab4b247`. Ветка `astra/update-reliability`.
Перед началом — `git fetch origin main`, `git rev-parse origin/main`, `gh pr list --state open --json number,title,headRefName`, `gh run view 50327248827 --json headSha,jobs`.
Открытых PR не было. На базе прошли UI, Linux и Windows unit, сборка x64 ещё выполнялась.
Порядок коммитов и полные SHA даёт команда
`git log --reverse --format='%H %s' 4a46babbc7a306f7f5c7bec0529366d21ab4b247..astra/update-reliability`.

## 1. Confirm update restart only after successful process creation

В исходном обработчике ответ об успехе предшествовал очереди RestartToUpdate. Ошибка spawn_self попадала только в лог.
Для красной проверки воспроизведён прежний порядок в выделенной функции launch с телом
`reply(Ok(())); spawn().is_ok()`. Подмена запуска во временном профиле вернула PermissionDenied,
а ответы были успешными до запуска в обеих попытках. Это изолированное воспроизведение порядка вызовов.
Теперь команда использует эту функцию с реальным результатом запуска. Только успех ставит выход в очередь.
При отказе IPC возвращает ошибку, существующий обработчик настроек снимает блокировку.

- `CARGO_INCREMENTAL=0 cargo test --locked --lib update::install::tests::denied_launch` — до исправления 1 ошибка, после 1 пройден.
- `(cd ui-tests && npx playwright test tests/settings.spec.js -g 'denied update launch' --workers=1)` — до исправления отсутствовала причина отказа.
- `(cd ui-tests && npx playwright test tests/settings.spec.js -g 'denied update launch|Install keeps' --workers=1)` — 2 пройдены, включая повторную отправку.
- `CARGO_INCREMENTAL=0 cargo test --locked --lib update::` — 23 пройдены на Linux.
- `cargo fmt --all --check && git diff --check` — успешно.

Локально нет Windows/CEF. Linux без shell не компилирует обработчик IPC. В Playwright подменён хост.
Следующий шаг — воспроизвести поздний отказ дельты и проверить общий бюджет при переходе к установщику.

## 2. Share one monotonic deadline across update attempts and launch

Предыдущий коммит — `34165d7b5bbf6c93a790598dfdc09931aada39ff`.
На базе дельта получала 20 минут, резервный путь получал ещё 20 минут, а запросы метаданных,
контрольных сумм и установщика каждый использовал весь этот интервал. IPC в bridge.js ждёт 21 минуту.
Воспроизведение без ожидания по часам моделирует отказ за три секунды до конца. До изменения
`remaining` возвращала константу INSTALL_TIMEOUT как в старом вызове, а launch игнорировала время.
Подмена запросов получила [1200, 1200, 1200] секунд. Запоздалый вызов запустил бы процесс один раз.

Один Instant создаётся при приёме установки в Rust. Он передаётся обеим попыткам и запросам диапазонов.
Внешний timeout_at ограничивает ожидание сети и планирования. Перед подготовкой и непосредственно
перед запуском проверяется тот же предел. Уже начавшаяся синхронная запись может завершиться позже,
но её результат не даёт разрешения на запуск. Срок IPC, проверки файлов и маршрутизация сохранены.

- `CARGO_INCREMENTAL=0 cargo test --locked --lib update::install::tests::late_` — 2 ошибки до правки, оба теста прошли после неё. С дополнительной проверкой реальных функций загрузки и запрещающей подменой маршрута прошли 3. Остатки [1200, 3], после истечения 0 запусков.
- `CARGO_INCREMENTAL=0 cargo test --locked --lib update::` — 26 пройдено.
- `CARGO_INCREMENTAL=0 cargo clippy --locked --all-targets -- -D warnings` и `cargo fmt --all --check && git diff --check` — успешно.
- `python3 scripts/check-ipc-args.py` — 169 команд, 0 подозрительных.

Не проверены реальная медленная сеть, сон Windows и загрузка исполняемых файлов в CEF.
Следующий шаг — конкурентные запросы двух окон и освобождение права на установку при отмене.
