# Velocity Browser

Быстрый браузер для Windows на движке Microsoft Edge (WebView2). Вкладки,
менеджер прокси, защита приватности и профили — в одном окне.

Версия 0.1.37. [Скачать последнюю сборку](https://github.com/Roskud/Browser-velocity/releases/latest).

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

## Главное

- **Прокси.** HTTP, HTTPS, SOCKS5 и VPN-ключи VLESS; ротация и резервные
  серверы. Если рабочего прокси нет, соединение не идёт напрямую.
- **Приватность.** Блокировка рекламы и трекеров, разрешения сайтов и очистка
  данных под вашим контролем, проверки утечек адреса.
- **Перенос.** Закладки и историю можно перенести из Chrome, Edge, Яндекс
  Браузера, Opera, Brave, Vivaldi и Firefox. Входы на сайты (cookie) переносятся
  не у всех: новые Chrome и Edge шифруют их так, что Velocity не может прочитать,
  и тогда придётся войти заново — браузер предупреждает об этом заранее.
  Расширения Chromium-браузеров ставятся заново из магазина; Firefox-расширения
  не переносятся. Пароли можно импортировать из файла CSV, который экспортирует
  браузер (в «Настройки» → «Перенос данных»); автозаполнения нет.
- **Расширения.** Установка из Chrome Web Store и Microsoft Edge Add-ons с
  показом разрешений до установки.

Velocity не делает пользователя анонимным: прокси скрывает сетевой адрес, но
вход на сайты и cookie по-прежнему позволяют узнать, кто это. Ограничения
подробно — в [docs/LIMITATIONS.md](docs/LIMITATIONS.md).

## Установка

Нужны Windows 10 или 11 (x64). Движок WebView2 уже есть в Windows 11; если его
нет, установщик предложит скачать его с сайта Microsoft.

Скачайте установщик `VelocityBrowser-<версия>-setup.exe` со страницы
[Releases](https://github.com/Roskud/Browser-velocity/releases/latest) или
`velocity.exe` — браузер одним файлом без установки. Файлы не подписаны
сертификатом, поэтому SmartScreen предупредит о неизвестном издателе;
контрольные суммы лежат в `SHA256SUMS.txt`. Подробности — в
[docs/INSTALL.md](docs/INSTALL.md).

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
