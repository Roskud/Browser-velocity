# Использование

## Горячие клавиши

| Сочетание | Действие |
| --- | --- |
| Ctrl+T / Ctrl+W / Ctrl+Shift+T | Новая вкладка / закрыть / вернуть закрытую |
| Ctrl+Tab, Ctrl+Shift+Tab, Ctrl+1…9 | Переключение вкладок |
| Ctrl+Shift+K | Дублировать вкладку |
| Ctrl+Shift+A | Поиск по открытым вкладкам окна |
| Ctrl+Shift+S | Снимок страницы (PNG в папку загрузок) |
| Ctrl+Shift+PageUp / PageDown | Переместить вкладку |
| Ctrl+N / Ctrl+Shift+N | Новое окно / приватное окно |
| Ctrl+L, F6, Alt+D | Адресная строка |
| Alt+Home | Домашняя страница |
| Alt+← / Alt+→, F5, Ctrl+F5, Esc | Назад / вперёд, обновить, обновить без кеша, остановить |
| Ctrl+F, F3 / Shift+F3 | Поиск на странице |
| Ctrl++ / Ctrl+− / Ctrl+0, F11 | Масштаб, полный экран |
| Ctrl+H / Ctrl+J / Ctrl+Shift+O | История / загрузки / закладки |
| Ctrl+D, Ctrl+Shift+B | Добавить закладку, панель закладок |
| Ctrl+Shift+Delete | Очистка данных |
| Alt+P / Alt+R | Выбор прокси / следующий прокси ротации |
| Ctrl+Shift+M | Выключить звук вкладки |
| F12, Ctrl+Shift+I | Инструменты разработчика (если включены в настройках) |

## Внутренние страницы

`velocity://newtab`, `settings`, `history`, `bookmarks`, `downloads`, `proxy`,
`privacy`, `profiles`, `extensions`, `performance`, `about`.

## Командная строка

```text
velocity [ПАРАМЕТРЫ] [АДРЕС]...
  --profile <ID>         запустить с указанным профилем
  --user-data-dir <DIR>  хранить все данные в DIR
  --private              открыть приватное окно
  --new-window           открыть адреса в новом окне
  --native-frame         стандартный заголовок окна Windows
  --log-level <LEVEL>    error | warn | info | debug | trace
```

Служебные ключи `--diagnose`, `--self-test <FILE>` и `--allow-extensions`
описаны в [TESTING.md](TESTING.md).

## Где хранятся данные

`%LOCALAPPDATA%\Velocity Browser`. Каждый профиль — свой каталог внутри него.
