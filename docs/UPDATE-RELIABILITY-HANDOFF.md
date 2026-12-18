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
