# Velocity на Servo — WebAuthn (passkey, ключи безопасности)

Ведёт агент B (issue #16, задачи B4).

## Что есть в Servo 0.8

Ничего: `navigator.credentials.create/get` в servo-script отвечают
`NotSupportedError` (`dom/credentialmanagement/credentialscontainer.rs`).
Без своей реализации вход по passkey и ключу безопасности (GitHub, Google,
Microsoft) на Servo не работает.

## Как это устроено в Velocity

Три части:

1. **Скрипт в странице** — `src/security/webauthn.js`. Ставится в верхний
   документ до скриптов страницы, поверх моста слоя движка (объект
   `__velocityWebAuthnTransport` с `request(kind, payload)`). Он заменяет
   `navigator.credentials.create/get` для `publicKey` и даёт
   `PublicKeyCredential`, `AuthenticatorAttestationResponse`,
   `AuthenticatorAssertionResponse` с методами, которыми пользуются сайты:
   `getTransports`, `getAuthenticatorData`, `getPublicKey`,
   `getPublicKeyAlgorithm`, `toJSON`, `parseCreationOptionsFromJSON`,
   `parseRequestOptionsFromJSON`, `AbortSignal`. Сам он ничего не решает:
   переводит байты в base64url и ответы — в объекты.
   `mediation: "conditional"` (автоподстановка в поле входа) пока не
   поддерживается: `isConditionalMediationAvailable()` — `false`.
2. **Проверки браузера** — `src/security/webauthn.rs`. Origin — тот, что мост
   записал до скриптов страницы, а не тот, что называет страница.
   - `rp_id_allowed`: только безопасный origin с доменом (https или http на
     localhost), только свой домен или родительский, который не является
     публичным суффиксом (список суффиксов передаётся — у Servo он есть:
     `net_traits::pub_domains`). Так `evil.github.io` не получит
     `rpId = "github.io"`.
   - `client_data_json`: пишет браузер (тип, challenge, origin,
     `crossOrigin: false` — мост есть только у верхних документов).
   - `registration` / `assertion`: разбор и ограничения параметров (длины
     challenge и id, алгоритмы, список ключей, тайм-аут 15 с – 10 мин).
3. **Ответ странице** — `src/security/webauthn_response.rs`: JSON, из
   которого скрипт строит объекты, и то, что браузеры выводят сами: открытый
   ключ в SubjectPublicKeyInfo из COSE-ключа в authenticator data — ES256,
   EdDSA, RS256 (сверено побайтно с OpenSSL); другие алгоритмы передаются без
   выведенного ключа.

## Чего ещё нет

- **Проверки с настоящим аутентификатором.** Вызов системы сделан в
  отдельном crate `engines/velocity-webauthn` (чтобы фича
  `Win32_Networking_WindowsWebServices` крейта `windows` не попадала в
  корневой `Cargo.toml`): `make_credential` / `get_assertion` /
  `cancel_current` поверх `webauthn.dll` (Windows Hello, USB/NFC/BLE-ключи,
  телефон). Версия структур берётся по `WebAuthNGetApiVersionNumber()`,
  заполняются только поля этой версии; приватное окно —
  `bBrowserInPrivateMode`; ошибки системы — как `DOMException` страницы.
  Тайм-аут браузер соблюдает сам: по его истечении церемония отменяется
  (`WebAuthNCancelCurrentOperation`). Найдено в CI: без пользователя система
  ждала больше 5 минут при тайм-ауте 15 секунд. После исправления (CI, Windows, API
  версии 7): церемония без пользователя закончилась через 16 с отказом
  `NotAllowedError` — отмена работает, структуры система приняла.
  В CI (workflow «WebAuthn (Windows)») проверяется только то, что можно без
  человека: `webauthn.dll` отвечает; ответ на церемонию без пользователя
  печатается. С настоящим ключом и Windows Hello не проверялось.
- ~~Подключения скрипта к мосту и вызова `velocity-webauthn` из бэкенда~~ —
  сделано (агент A, `engines/velocity-servo/src/webauthn.rs`):
  - в верхний документ вкладки до скриптов страницы ставятся транспорт со
    своим секретом вида и `webauthn.js`;
  - запрос — `prompt` с меткой `\u{1}velocity-webauthn`, секретом и адресом
    документа, прочитанным до скриптов страницы; без верного секрета
    отбрасывается и никогда не показывается;
  - проверки браузера идут по этому адресу. Список публичных суффиксов —
    Servo (`pub_domains`), `localhost` считается сайтом, как в Chrome;
  - системный вызов — в отдельном потоке, с `HWND` окна браузера и признаком
    приватного окна;
  - ответ уходит в страницу через неперезаписываемую функцию, которая
    проверяет секрет.

  Проверено под Xvfb на Linux: `isUserVerifyingPlatformAuthenticatorAvailable`
  → `false`, `create` на `http://localhost` доходит до системы (на Linux её
  нет — `NotSupportedError`), `get` с чужим `rpId` → `SecurityError`. На
  Windows с настоящим ключом не проверялось.
- `conditional` mediation, расширения (`credProps`, `prf`, `largeBlob`).

## Проверено

- `cargo test --lib security::webauthn` (7 тестов) и сверка ключей с OpenSSL.
- `ui-tests/tests/webauthn-bridge.spec.js` (3 теста в Chromium поверх
  заменителя моста): что уходит браузеру, какие объекты получает страница,
  отказы как `DOMException`, отмена через `AbortSignal`.
- В Servo и с настоящим ключом — не проверялось (нет системного вызова и
  моста).
