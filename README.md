# Velocity Browser

Быстрый браузер для Windows на движке Microsoft Edge (WebView2). Вкладки,
встроенные прокси и VPN-подписки, защита приватности, перенос данных из других
браузеров и гибкая настройка внешнего вида — в одном окне.

Версия 0.1.44. [Скачать последнюю сборку](https://github.com/Roskud/Browser-velocity/releases/latest).

![Вкладки и адресная строка Velocity Browser, тёмная тема](docs/screenshot-chrome.png)

![Вкладки и адресная строка Velocity Browser, светлая тема](docs/screenshot-chrome-light.png)

## Как это выглядит

<table>
<tr>
<td width="50%"><img src="docs/screenshot-newtab.png" alt="Новая вкладка"></td>
<td width="50%"><img src="docs/screenshot-proxy.png" alt="Менеджер прокси"></td>
</tr>
<tr>
<td align="center"><sub>Новая вкладка</sub></td>
<td align="center"><sub>Менеджер прокси</sub></td>
</tr>
<tr>
<td width="50%"><img src="docs/screenshot-privacy.png" alt="Приватность"></td>
<td width="50%"><img src="docs/screenshot-extensions.png" alt="Расширения"></td>
</tr>
<tr>
<td align="center"><sub>Приватность</sub></td>
<td align="center"><sub>Расширения</sub></td>
</tr>
<tr>
<td width="50%"><img src="docs/screenshot-settings.png" alt="Настройки"></td>
<td width="50%"><img src="docs/screenshot-performance.png" alt="Производительность"></td>
</tr>
<tr>
<td align="center"><sub>Настройки</sub></td>
<td align="center"><sub>Производительность</sub></td>
</tr>
<tr>
<td width="50%"><img src="docs/screenshot-history.png" alt="История"></td>
<td width="50%"><img src="docs/screenshot-bookmarks.png" alt="Закладки"></td>
</tr>
<tr>
<td align="center"><sub>История</sub></td>
<td align="center"><sub>Закладки</sub></td>
</tr>
</table>

## Возможности

### Интерфейс и оформление
- Современный вид: плавающие вкладки-пилюли, плавные анимации вкладок, меню
  и страниц, светлая, тёмная или **системная** тема (по умолчанию, меняется
  вместе с Windows без перезапуска), шесть цветов акцента.
- Раздел «Внешний вид» → «Кастомизация» и «Оформление»: размер текста
  интерфейса, скругление углов, цветная панель вкладок, кнопки закрытия на
  вкладках, значки в меню, тонкие полосы прокрутки, фон новой вкладки
  («Сияние», «Северное сияние»). Каждый эффект включается и выключается
  отдельно, кнопка «Сбросить оформление» возвращает всё как было.
- Интерфейс на русском, английском и украинском.

### Вкладки, звук и загрузки
- Громкость каждой вкладки от 0 до 300% (правый клик по вкладке), с быстрым
  сбросом на 100% и выключением звука. Усиление не сбрасывается при смене
  видео или трека.
- Спящие и выгруженные фоновые вкладки экономят память; страница
  «Производительность» показывает память и процессор каждого процесса.
- Загрузки с надёжным прогрессом (в том числе мгновенные и без размера),
  вопрос «куда сохранять» по желанию.

### Прокси и VPN
- HTTP, HTTPS, SOCKS5 и VPN-ключи: VLESS (REALITY, TLS, gRPC, XHTTP,
  WebSocket, HTTPUpgrade), Hysteria 2 (`hy2://`).
- Подписки как в Happ, v2rayN и Clash: браузер сам подбирает заголовки
  клиента, если панель отдаёт обычным браузерам HTML-заглушку; понимает
  Base64 и текстовые списки ссылок, Xray JSON, Clash YAML, а также
  название подписки и остаток трафика (`profile-title`,
  `subscription-userinfo`).
- Избранные серверы закреплены сверху списка и в быстром меню прокси.
- Ротация, резервные серверы и kill switch: если рабочего прокси нет,
  соединение не идёт напрямую. Локальные адреса (`localhost`) для входа
  в приложения идут мимо прокси.

### Внешние приложения
- Ссылки вида `tg://`, `opengate://`, `happ://` и другие открывают
  приложение через баннер подтверждения, как в Edge: имя приложения,
  «Открыть», «Отмена» и «Всегда разрешать для этого сайта». Вкладка при этом
  не падает с ошибкой «Соединение прервано».

### Приватность
- Блокировка рекламы и трекеров, защита от трекинга WebView2, политика
  WebRTC, разрешения сайтов и очистка данных при выходе.
- Пароли хранятся в зашифрованном хранилище Windows (DPAPI).

### Перенос данных
- Закладки, история, открытые вкладки и входы на сайты из Chrome, Edge,
  Яндекс Браузера, Opera, Brave, Vivaldi и Firefox. Если исходный браузер
  открыт и держит файлы, Velocity предложит закрыть его и повторит; по ходу
  переноса видно, какой этап идёт и что перенесено.
- Новые Chrome и Edge шифруют cookie так, что их нельзя прочитать: тогда
  браузер предупредит заранее, и cookie можно перенести из файла (JSON или
  Netscape). Пароли переносятся из файла CSV.

### Расширения
- Установка из Chrome Web Store и Microsoft Edge Add-ons с показом
  разрешений до установки.

Velocity не делает пользователя анонимным: прокси скрывает сетевой адрес, но
вход на сайты и cookie по-прежнему позволяют узнать, кто это. Ограничения
подробно — в [docs/LIMITATIONS.md](docs/LIMITATIONS.md).

## Установка

Нужны Windows 10 или 11 (x64). Движок WebView2 уже есть в Windows 11; если его
нет, установщик предложит скачать его с сайта Microsoft.

1. Откройте страницу [Releases](https://github.com/Roskud/Browser-velocity/releases/latest).
2. Скачайте установщик `VelocityBrowser-<версия>-setup.exe` или
   `velocity.exe` — браузер одним файлом без установки.
3. Файлы не подписаны сертификатом, поэтому SmartScreen предупредит о
   неизвестном издателе («Подробнее» → «Выполнить в любом случае»).
   Контрольные суммы лежат в `SHA256SUMS.txt`.

Браузер сам сообщает о новой версии и обновляется по кнопке «Обновить
сейчас»; можно и вручную поставить новую версию поверх старой — данные
профиля сохраняются. Подробности — в [docs/INSTALL.md](docs/INSTALL.md).

## Сборка из исходников

```bash
rustup default stable
cargo build --release          # target\release\velocity.exe
```

Установщик собирается NSIS, проверки перед коммитом — `cargo fmt`, `cargo
clippy`, `cargo test` и тесты интерфейса в `ui-tests` (Playwright). Всё это —
в [docs/BUILD.md](docs/BUILD.md) и [docs/TESTING.md](docs/TESTING.md).

## Версии

Номер версии растёт после каждого законченного блока изменений; что вошло в
каждую версию, написано в [CHANGELOG.md](CHANGELOG.md) и на странице
[Releases](https://github.com/Roskud/Browser-velocity/releases).

## Документация

- [USAGE.md](docs/USAGE.md) — горячие клавиши, командная строка
- [BUILD.md](docs/BUILD.md) — сборка из исходников
- [PROXY.md](docs/PROXY.md) — менеджер прокси подробно
- [LIMITATIONS.md](docs/LIMITATIONS.md) — известные ограничения
- [TESTING.md](docs/TESTING.md) — что и как проверяется
- [SECURITY.md](docs/SECURITY.md) — модель безопасности и отчёт аудита
- [PERFORMANCE.md](docs/PERFORMANCE.md) — отчёт о производительности
- [ARCHITECTURE.md](docs/ARCHITECTURE.md) — устройство и причины решений
- [INSTALL.md](docs/INSTALL.md) — установка, обновление, удаление
- [CHANGELOG.md](CHANGELOG.md) — история версий
- [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md) — сторонние компоненты и лицензии
