# third_party

Копии крейтов [pulsar](https://github.com/Morvex885/pulsar) тега `v0.9.0` с правками под
`aarch64-linux-android`. Подключены через `[patch]` в `Cargo.toml`; копию и запись `[patch]`
удалить, когда правка попадёт в тег pulsar.

`pulsar-esphome` — копия `satellite/crates/pulsar-esphome`, член workspace: её тесты идут в
`make test` на Linux и в CI (на macOS она не собирается):

- `Cargo.toml`: `pulsar-core` из этого workspace вместо соседнего пути
- `src/server/entities.rs`: select «Clock face» объявляется и обслуживается и без `has_clock` —
  когда `clock_faces` непуст (`clock_face_listed()`); остальные «часовые» сущности остаются под
  `has_clock`. Нужно станции со своим экраном вместо часов pulsar-clock
- `src/types.rs`, `src/server/entities.rs`: флаг `ApiConfig.clock_core_only` (по умолчанию
  `false`): при `true` вместе с `has_clock` Switch «Clock display», Number «Clock brightness»,
  Select «Clock music» и Switch «Clock spoken numbers» не объявляются, их состояния не
  отправляются и не публикуются; остальные «часовые» сущности (select «Clock face», switch
  «Clock colon blink», select «Clock format», select «Clock text size», действие clock_show_face,
  Number «Clock text speed», Text «Clock text» и действие clock_show_text) остаются под
  `has_clock`. Тот же экран вместо часов, но без их ядра (инициализатор `ApiConfig` в
  `src/bin/api_selftest.rs` дополнен полем)
- `src/types.rs`, `src/messages.rs`, `src/server/entities.rs`, `src/server/commands.rs`:
  select «Clock text size» — сущности нет в upstream: ключ `SELECT_CLOCK_TEXT_SIZE: u32 = 48`
  (не переиспользуется), варианты `Middle`/`Large` в статике `CLOCK_TEXT_SIZES` (без поля в
  `ApiConfig`), объявление и состояние под `has_clock`, команда валидирует варианты. Размер
  своего текста на экране
- `src/types.rs`, `src/server/entities.rs`: `SensorId::WifiSignal` и `Publish::Sensor(WifiSignal)`:
  устройство публикует уровень сигнала через `publish_sensor`, а диагностика меняет значение только
  при успешном чтении `/proc/net/wireless` (`wireless_rssi`). На Android в этом файле нет `wlan0`,
  уровень читает демон через `iw` (`CLAUDE.md`, «Wi-Fi signal»)
- тесты: «Mini» получает пустые `clock_faces`; добавлены
  `clock_face_select_needs_the_clock_or_its_own_options`,
  `clock_core_only_keeps_the_face_the_colon_and_the_format`,
  `a_device_published_rssi_goes_to_subscribers`, `failed_wireless_read_keeps_the_published_rssi`

`pulsar-lan` — копия `satellite/crates/pulsar-lan` без `src/bin/` и `tests/probe_locale.rs`
(вне `members`: использует netlink и не собирается вне Linux; проверяется только сборкой под
Android — `make clippy` и `cargo check -p pulsar-max`):

- `Cargo.toml`: `pulsar-core` из этого workspace вместо соседнего пути
- `src/mdns.rs`: свои `RTMGRP_LINK` / `RTMGRP_IPV4_IFADDR` (в libc для Android их нет); проверки
  раскладки `ifinfomsg` собраны только вне Android (`cfg(not(target_os = "android"))`), сама копия
  на macOS не собирается

`pulsar-sendspin` — копия `satellite/crates/pulsar-sendspin` без `src/sink.rs` (вывод в ALSA через
`pulsar-alsa`, которого на Android нет), `src/gain.rs`, `src/bin/` и `tests/probe_locale.rs`:

- `src/lib.rs`: трейт `AudioOutput` и структура `Written`; `SendspinConfig.output` вместо
  `SendspinConfig.model`
- `src/sink.rs`: новый адаптер — даёт `service.rs` методы удалённого вывода (номера старта звука,
  отзыв старта, готовность после первого сыгранного кадра, время конца звучания) над
  `Arc<dyn AudioOutput>`; протокол запросов взят у удалённого `sink.rs`
- `src/service.rs`: одна строка — `Sink::new(cfg.output.clone())`; тестовый модуль upstream, собранный
  вокруг ALSA, удалён
- `src/messages.rs`: удалены сообщения, которые читал только ALSA-вывод
- `build.rs`: на Android — статические `c++_static` и `c++abi` вместо `libc++_shared.so`, которой
  на станции нет; путь к `CMakeLists.txt` в комментарии
- `Cargo.toml`: зависимости из этого workspace, без `pulsar-alsa`

`sendspin-cpp/` — `fetch.sh` и `CMakeLists.txt` из `satellite/third_party` pulsar (те же
закреплённые коммиты и роли). В `CMakeLists.txt` добавлены минимальная версия CMake 3.18 и
отключение `_FORTIFY_SOURCE` для `noise-c/src/protocol/patterns.c`: NDK включает его по умолчанию,
а `noise_pattern_expand` передаёт `memchr` длину больше массива шаблона (конец шаблона внутри,
лишнего не читается), и bionic прерывает процесс по одной этой длине.

`make` скачивает исходники в `sendspin-cpp/src/` (вне git; заново, если изменился `fetch.sh`) и
собирает статические библиотеки CMake-тулчейном NDK в `build/sendspin-cpp/` (с нуля при смене
`CMakeLists.txt`, NDK или API).
