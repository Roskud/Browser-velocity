# Velocity Cookie Helper (расширение для Chrome и Edge)

Небольшое открытое Manifest V3 расширение для Google Chrome и Microsoft Edge.
Позволяет легально перенести активные сессии (`v20`, App-Bound Encryption) в **Velocity Browser** без взлома системных служб и без передачи данных сторонним серверам.

## Почему требуется расширение

Начиная с Chromium 127+, Chrome и Edge шифруют cookie ключом App-Bound Encryption (`v20`), который системная служба `IElevator` расшифровывает только для самого бинарного файла `chrome.exe` / `msedge.exe`.
Внутри самого Chrome/Edge расширение с правом `"cookies"` получает уже расшифрованные браузером cookie через штатный API `chrome.cookies.getAll(...)` строго по действию пользователя.

## Как установить

1. Откройте `chrome://extensions` (в Chrome) или `edge://extensions` (в Microsoft Edge).
2. Включите **Режим разработчика** (*Developer mode*).
3. Нажмите **Загрузить распакованное** (*Load unpacked*) и выберите папку `tools/cookie-helper-extension`.

## Как перенести входы в Velocity

1. Нажмите на значок **Velocity Cookie Helper** на панели расширений в Chrome/Edge.
2. Выберите **«Все сайты профиля»** (или только текущий сайт).
3. Нажмите **«Скопировать JSON для Velocity»** (или **«Сохранить файл velocity-cookies.json»**).
4. Откройте в Velocity: **Настройки → Перенос данных → Cookie (входы на сайты) из файла или буфера**, нажмите **«Вставить из буфера»** (или выберите сохранённый файл).
