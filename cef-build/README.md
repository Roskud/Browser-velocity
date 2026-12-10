# CEF с проприетарными кодеками

Официальные сборки CEF (cef-builds.spotifycdn.com), на которых собирается
браузер, намеренно не содержат кодеков H.264 и AAC
([cef#3559](https://github.com/chromiumembedded/cef/issues/3559)). Без них
не воспроизводится видео сайтов, которые отдают только эти форматы: Rutube,
VK Видео и большинство российских видеосайтов. Самотест браузера сообщает, что
движок воспроизводит (`formats through Media Source: h264- aac- …`).

Здесь движок собирается из исходников CEF и Chromium с
`proprietary_codecs=true ffmpeg_branding=Chrome` — workflow
[`.github/workflows/cef-codecs.yml`](../.github/workflows/cef-codecs.yml),
только Windows x64, версия в [`CEF_VERSION`](CEF_VERSION) (та, под которую
собран крейт `cef`).

- Запуск: Actions → «CEF with codecs» → Run workflow. Chromium собирается
  на раннере GitHub почти сутки, задача ограничена шестью часами, поэтому
  сборка — цепочка задач: каждая собирает около пяти часов, упаковывает дерево
  и передаёт следующей.
- Готовый «minimal»-дистрибутив остаётся артефактом `cef-distrib-windows64`
  (90 дней) и публикуется релизом `cef-<версия>` (не «последним»: обновление
  браузера читает только его собственные релизы) с SHA-256 и `args.gn`.
- Следующая сборка той же ветки начинает с объектов предыдущей и
  пересобирает только изменившееся.

Скрипты взяты из [KodeinKoders/BoCEFwPC](https://github.com/KodeinKoders/BoCEFwPC)
(MIT, см. [LICENSE](LICENSE)) и оставлены только для этой платформы.

H.264, AAC и HEVC во многих странах защищены патентами: тот, кто
распространяет сборку с ними, отвечает за применимые лицензии.

## Подключение к браузеру

Когда сборка готова, в `cef-build/DISTRIB.json` записывается, где она лежит:

```json
{
  "name": "cef_binary_<версия>_windows64_minimal.tar.bz2",
  "url": "https://github.com/Roskud/Browser-velocity/releases/download/cef-<версия>/cef_binary_<версия>_windows64_minimal.tar.bz2",
  "sha256": "<SHA-256 из .sha256 рядом с архивом>"
}
```

С этим файлом CI (`ci.yml`, шаг «CEF with codecs») скачивает архив, сверяет
SHA-256, раскладывает его скриптом [`use-distrib.py`](use-distrib.py) так же,
как это делает загрузка крейта `cef`, и собирает браузер на нём (`CEF_PATH`).
Самотест такой сборки обязан показать `h264+ aac+` — иначе CI падает. Без
файла браузер собирается на официальном CEF, как раньше.
