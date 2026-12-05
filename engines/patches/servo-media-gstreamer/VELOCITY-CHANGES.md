# servo-media-gstreamer 0.8.0 — изменения Velocity

Это crate `servo-media-gstreamer` 0.8.0 из crates.io (проект Servo),
подключаемый через `[patch.crates-io]`. Он остаётся под лицензией MPL-2.0
(заголовки файлов сохранены); изменения Velocity помечены в коде
комментариями «Velocity:».

1. Выключенная вкладка (`WebView::set_audio_muted`, см.
   `engines/patches/servo-constellation/VELOCITY-CHANGES.md`):
   - `player.rs`: `MediaInstance::mute` — это выключение вкладки браузером,
     отдельно от `muted`, который ставит страница (`el.muted`). Плеер молчит,
     если выключено хоть одно из двух, так что страница не может включить
     звук выключенной вкладки. Раньше `mute` менял тот же признак, что и
     страница. Плеер, ещё не настроенный, получает выключение при настройке.
     `GStreamerPlayer::velocity_output_muted` — молчит ли плеер (для тестов).
   - `lib.rs`: бэкенд помнит выключенные документы (`ClientContextId`), и
     плеер или аудиоконтекст, созданный в таком документе позже, сразу
     выключен. Раньше `mute` действовал только на уже созданные.
2. Громкость вкладки (`WebView::set_audio_volume`, см.
   `engines/patches/servo-constellation/VELOCITY-CHANGES.md`):
   - `velocity_volume.rs` (новый): уровень звука документа
     (`ClientContextId`), 0–3, задаёт браузер для всей вкладки
     (`velocity_set_tab_level`); бэкенд записывает каждый новый плеер
     (`register`), и тот сразу получает уровень своего документа.
   - `player.rs`: плеер играет с громкостью страницы (`el.volume`), умноженной
     на уровень вкладки (`PlayerInner::tab_level`); ещё не настроенный плеер
     получает уровень при настройке. `velocity_output_volume` — громкость,
     с которой плеер играет (для тестов).
   Web Audio (аудиоконтексты) уровень не меняет.
