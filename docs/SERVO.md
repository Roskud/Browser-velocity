# Velocity на Servo

Экспериментальная работа: второй движок для Velocity — Servo
(https://github.com/servo/servo, лицензия MPL-2.0), — рядом с WebView2.
Стабильная версия остаётся на WebView2; сборки на Servo выходят только как
pre-release (вида `v0.2.0-servo.N`) и никогда не становятся «Latest».

## Этап 0 — разведка (идёт)

Проверено по исходному коду crate `servo` 0.8.0 (crates.io, ноябрь 2026):

- Servo встраивается как библиотека: `ServoBuilder`, `WebViewBuilder`,
  делегат `WebViewDelegate` (события загрузки, заголовка, адреса, диалогов,
  разрешений, контекстного меню).
- Отрисовка: в окно (`WindowRenderingContext`), вне экрана
  (`OffscreenRenderingContext`) и программная, без экрана
  (`SoftwareRenderingContext`) — на ней работает проверка этапа 0 на CI.
- Сеть: настройки `network_http_proxy_uri` / `network_https_proxy_uri` —
  весь трафик можно направить в локальный шлюз прокси Velocity, как у
  WebView2. Запрос пароля прокси приходит embedder'у (`AuthenticationRequest`).
- Перехват запросов (`WebResourceLoad::intercept`) — основа для внутренних
  страниц `velocity://` и для блокировки рекламы.
- Скрипты страницы: `evaluate_javascript`, внедрение своих скриптов и стилей
  (`UserContentManager`) — основа для моста страниц Velocity и, со временем,
  content scripts расширений.
- Снимок страницы (`take_screenshot`), масштаб, история вперёд/назад, фокус,
  ввод (мышь, клавиатура, колесо, IME), тема.

Пока не проверено и требует работы (не утверждается, что есть):

- Сборка на Windows и Linux CI: идёт в `.github/workflows/servo.yml`
  (`engines/servo-probe`). Сборка Servo тяжёлая (SpiderMonkey, WebRender).
- Совместимость с реальными сайтами — будет измеряться на этапе 2.
- Расширения Chrome — в Servo их нет; это отдельный большой этап.
- Passkey (WebAuthn), DRM — в Servo нет. DRM (Widevine) недоступен вовсе:
  это закрытая лицензия Google.

## Проверка этапа 0 (`engines/servo-probe`)

Отдельный crate вне сборки браузера. Без экрана:

1. запускает Servo с программной отрисовкой;
2. открывает `http://probe.velocity.invalid/` — такого сайта нет, ответить
   может только прокси, который задан в настройках Servo (подставной, внутри
   проверки);
3. выполняет скрипт страницы и спрашивает её `document.title` и `6*7`;
4. делает снимок и проверяет, что страница нарисована её цветом.

Каждая проверка печатается; код выхода — все ли прошли.
