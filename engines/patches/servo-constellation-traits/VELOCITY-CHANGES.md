# servo-constellation-traits 0.8.0 — изменения Velocity

Это crate `servo-constellation-traits` 0.8.0 из crates.io (проект Servo),
подключаемый через `[patch.crates-io]`. Он остаётся под лицензией MPL-2.0
(заголовки файлов сохранены); изменения Velocity помечены в коде
комментариями «Velocity:».

1. `lib.rs`: сообщение `EmbedderToConstellationMessage::VelocitySetAudioMuted(WebViewId, bool)`
   — выключить или включить весь звук WebView (`WebView::set_audio_muted`
   в `engines/patches/servo`, обработка в `engines/patches/servo-constellation`).
