# servo-net-traits 0.8.0 — изменения Velocity

Crate `servo-net-traits` 0.8.0 из crates.io (проект Servo), MPL-2.0;
изменения помечены комментариями «Velocity:».

1. `lib.rs`, `NetworkError::from_hyper_error`: причина ошибки сети пишется
   со всей цепочкой источников («client error (Connect): dns error: …»), а не
   только верхним сообщением. По нему браузер отличает ненайденное имя от
   отказа в соединении и таймаута и показывает свою страницу ошибки с
   верной причиной (`engines/velocity-servo/src/neterror.rs`).
2. `lib.rs`, `CoreResourceMsg::VelocityAllCookies` и
   `ResourceThreads::velocity_all_cookies`: все cookies хранилища для
   встраивающего кода, у каждого признак «только хост» (ответ — в патче
   servo-net, пункт 7). Servo перечислял встраивающему коду только сайты.
3. `lib.rs`, `CoreResourceMsg::VelocityForget` и
   `ResourceThreads::velocity_forget`: забыть всё, что сеть этих потоков
   хранит о сеансе (ответ — в патче servo-net, пункт 11). Нужно приватному
   просмотру: новый приватный сеанс не должен узнавать прежний.
