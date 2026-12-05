# servo-constellation 0.8.0 — изменения Velocity

Crate `servo-constellation` 0.8.0 из crates.io (проект Servo), MPL-2.0;
изменения помечены комментариями «Velocity:».

1. `constellation.rs`, `handle_new_top_level_browsing_context`: новый WebView
   создаётся приватным, если так сказал встраивающий код
   (`NewWebViewDetails::is_private`). Раньше всегда `false`. Вспомогательные
   WebView (`window.open`) по-прежнему так же приватны, как их opener.
