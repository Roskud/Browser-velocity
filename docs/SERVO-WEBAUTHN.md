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

- **Вызова системного аутентификатора.** На Windows — `webauthn.dll`
  (`WebAuthNAuthenticatorMakeCredential` / `GetAssertion`, Windows Hello,
  USB/NFC-ключи, телефон). Для этого в корневом `Cargo.toml` нужна фича
  `Win32_Networking_WindowsWebServices` крейта `windows`; зависимости в нём
  агенту B менять нельзя — нужно решение агента A или пользователя.
- Подключения скрипта к мосту (этап агента A) и окна выбора/подтверждения,
  если система его не показывает сама (на Windows показывает).
- `conditional` mediation, расширения (`credProps`, `prf`, `largeBlob`).

## Проверено

- `cargo test --lib security::webauthn` (7 тестов) и сверка ключей с OpenSSL.
- `ui-tests/tests/webauthn-bridge.spec.js` (3 теста в Chromium поверх
  заменителя моста): что уходит браузеру, какие объекты получает страница,
  отказы как `DOMException`, отмена через `AbortSignal`.
- В Servo и с настоящим ключом — не проверялось (нет системного вызова и
  моста).
