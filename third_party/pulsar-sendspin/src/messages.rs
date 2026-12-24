pulsar_core::messages! {
    #[cfg(not(sendspin_ffi))]
    without_cpp {
        Ru => "sendspin: сборка без sendspin-cpp",
        En => "sendspin: built without sendspin-cpp"
    }
    stream_end {
        Ru => "sendspin: конец потока",
        En => "sendspin: stream end"
    }
    persist_create(path: impl std::fmt::Display, err: impl std::fmt::Display) {
        Ru => "sendspin: не удалось создать {path}: {err}",
        En => "sendspin: cannot create {path}: {err}"
    }
    persist_write(path: impl std::fmt::Display, err: impl std::fmt::Display) {
        Ru => "sendspin: не удалось записать {path}: {err}",
        En => "sendspin: cannot write {path}: {err}"
    }
    persist_store(key: impl std::fmt::Display, err: impl std::fmt::Display) {
        Ru => "sendspin: не удалось сохранить ключ {key}: {err}",
        En => "sendspin: cannot store {key}: {err}"
    }
    #[cfg(sendspin_ffi)]
    transport(name: &str, result: &str) {
        Ru => "sendspin: команда управления {name} {result}",
        En => "sendspin: transport {name} {result}"
    }
    #[cfg(sendspin_ffi)]
    transport_sent {
        Ru => "отправлена",
        En => "sent"
    }
    #[cfg(sendspin_ffi)]
    transport_unavailable {
        Ru => "недоступна на сервере",
        En => "not offered by the server"
    }
    #[cfg(sendspin_ffi)]
    took_over {
        Ru => "sendspin: началось локальное воспроизведение, выхожу из группы",
        En => "sendspin: local playback took over, leaving the group"
    }
    #[cfg(sendspin_ffi)]
    identity_volatile {
        Ru => "sendspin: идентификатор не будет сохранён",
        En => "sendspin: identity will not persist"
    }
    #[cfg(sendspin_ffi)]
    start_exception {
        Ru => "sendspin: исключение при запуске клиента",
        En => "sendspin: client start threw an exception"
    }
    #[cfg(sendspin_ffi)]
    start_failed {
        Ru => "sendspin: не удалось запустить клиент",
        En => "sendspin: client start failed"
    }
    #[cfg(sendspin_ffi)]
    pairing_withdrawn {
        Ru => "sendspin: код сопряжения отозван",
        En => "sendspin: pairing code withdrawn"
    }
    #[cfg(sendspin_ffi)]
    pairing_prompt {
        Ru => "sendspin: подтвердите сопряжение на устройстве: нажмите кнопку действия",
        En => "sendspin: pairing needs confirmation on the device: press the action button"
    }
    #[cfg(sendspin_ffi)]
    missing_stream_params {
        Ru => "sendspin: запуск потока с неполными параметрами",
        En => "sendspin: stream start without complete parameters"
    }
    #[cfg(sendspin_ffi)]
    visualizer_end {
        Ru => "sendspin: конец потока визуализации",
        En => "sendspin: visualizer stream end"
    }
    #[cfg(sendspin_ffi)]
    loop_exception {
        Ru => "sendspin: исключение в цикле клиента",
        En => "sendspin: client loop threw an exception"
    }
    #[cfg(sendspin_ffi)]
    disconnected {
        Ru => "sendspin: сервер отключён",
        En => "sendspin: server disconnected"
    }
    #[cfg(sendspin_ffi)]
    pairing_confirmed {
        Ru => "sendspin: пользователь подтвердил сопряжение",
        En => "sendspin: pairing window confirmed by the operator"
    }
    #[cfg(sendspin_ffi)]
    listening(port: u16, name: &str, id: impl std::fmt::Display, access: &str) {
        Ru => "sendspin: слушаю ws://0.0.0.0:{port}/sendspin под именем «{name}», client_id {id}, доступ без сопряжения {access}",
        En => "sendspin: listening on ws://0.0.0.0:{port}/sendspin as '{name}', client_id {id}, unpaired access {access}"
    }
    #[cfg(sendspin_ffi)]
    enabled {
        Ru => "разрешён",
        En => "on"
    }
    #[cfg(sendspin_ffi)]
    disabled {
        Ru => "запрещён",
        En => "off"
    }
    #[cfg(sendspin_ffi)]
    pairing_token(tok: impl std::fmt::Display) {
        Ru => "sendspin: токен сопряжения {tok}",
        En => "sendspin: pairing token {tok}"
    }
    #[cfg(sendspin_ffi)]
    group_playing(name: &str) {
        Ru => "sendspin: группа {name} воспроизводит",
        En => "sendspin: group {name} state=playing"
    }
    #[cfg(sendspin_ffi)]
    group_stopped(name: &str) {
        Ru => "sendspin: группа {name} остановлена",
        En => "sendspin: group {name} state=stopped"
    }
    #[cfg(sendspin_ffi)]
    group(name: &str) {
        Ru => "sendspin: группа {name}",
        En => "sendspin: group {name}"
    }
    #[cfg(sendspin_ffi)]
    time_sync(error: impl std::fmt::Display) {
        Ru => "sendspin: погрешность синхронизации {error:.0} мкс",
        En => "sendspin: time sync error {error:.0} us"
    }
    #[cfg(sendspin_ffi)]
    pairing_started(id: impl std::fmt::Display) {
        Ru => "sendspin: сервер {id} начал сопряжение",
        En => "sendspin: pairing started by server {id}"
    }
    #[cfg(sendspin_ffi)]
    pairing_succeeded(id: impl std::fmt::Display) {
        Ru => "sendspin: сопряжение с сервером {id} выполнено",
        En => "sendspin: paired with server {id}"
    }
    #[cfg(sendspin_ffi)]
    pairing_failed(server_id: &str, cause: &str) {
        Ru => "sendspin: не удалось выполнить сопряжение с {server_id}: {cause}",
        En => "sendspin: pairing with {server_id} failed: {cause}"
    }
    #[cfg(sendspin_ffi)]
    abort_attempt_timeout {
        Ru => "истекло время ожидания",
        En => "attempt_timeout"
    }
    #[cfg(sendspin_ffi)]
    abort_concurrent_attempt {
        Ru => "уже идёт другая попытка сопряжения",
        En => "concurrent_attempt"
    }
    #[cfg(sendspin_ffi)]
    abort_method_not_supported {
        Ru => "способ сопряжения не поддерживается",
        En => "method_not_supported"
    }
    #[cfg(sendspin_ffi)]
    abort_pairing_code_mismatch {
        Ru => "код сопряжения не совпал",
        En => "pairing_code_mismatch"
    }
    #[cfg(sendspin_ffi)]
    abort_user_cancelled {
        Ru => "пользователь отменил сопряжение",
        En => "user_cancelled"
    }
    #[cfg(sendspin_ffi)]
    abort_unknown {
        Ru => "неизвестная причина",
        En => "unknown"
    }
    #[cfg(sendspin_ffi)]
    trust_paired {
        Ru => "sendspin: подключение с сопряжением",
        En => "sendspin: connection trust paired"
    }
    #[cfg(sendspin_ffi)]
    trust_unpaired {
        Ru => "sendspin: подключение без сопряжения",
        En => "sendspin: connection trust unpaired"
    }
    #[cfg(sendspin_ffi)]
    pairing_code(first: &str, rest: &str) {
        Ru => "sendspin: КОД СОПРЯЖЕНИЯ {first}-{rest} (введите его в Music Assistant)",
        En => "sendspin: PAIRING CODE {first}-{rest} (enter it in Music Assistant)"
    }
    #[cfg(sendspin_ffi)]
    stream_start(codec: &str, rate: impl std::fmt::Display, channels: impl std::fmt::Display, bits: impl std::fmt::Display) {
        Ru => "sendspin: начало потока {codec}, {rate} Гц/{channels} кан./{bits} бит",
        En => "sendspin: stream start {codec} {rate} Hz/{channels} ch/{bits} bit"
    }
    #[cfg(sendspin_ffi)]
    server_volume(v: impl std::fmt::Display) {
        Ru => "sendspin: громкость на сервере {v}",
        En => "sendspin: server volume {v}"
    }
    #[cfg(sendspin_ffi)]
    server_mute(muted: u8) {
        Ru => "sendspin: выключение звука на сервере: {muted}",
        En => "sendspin: server mute {muted}"
    }
    #[cfg(sendspin_ffi)]
    output_delay(ms: impl std::fmt::Display) {
        Ru => "sendspin: задержка вывода {ms} мс",
        En => "sendspin: output delay {ms} ms"
    }
    #[cfg(sendspin_ffi)]
    controller_state(commands: impl std::fmt::Display, volume: impl std::fmt::Display, muted: u8) {
        Ru => "sendspin: состояние контроллера: число команд {commands}, громкость группы {volume}, muted={muted}",
        En => "sendspin: controller state: {commands} commands, group volume {volume}, muted {muted}"
    }
    #[cfg(sendspin_ffi)]
    now_playing(artist: &str, title: &str) {
        Ru => "sendspin: сейчас играет: {artist} — {title}",
        En => "sendspin: now playing: {artist} - {title}"
    }
    #[cfg(sendspin_ffi)]
    visualizer_start(types: impl std::fmt::Display, rate_max: impl std::fmt::Display) {
        Ru => "sendspin: начало потока визуализации, число типов {types}, {rate_max} кадр/с",
        En => "sendspin: visualizer stream start, {types} types, {rate_max} fps"
    }
    #[cfg(sendspin_ffi)]
    connected(name: &str, id: impl std::fmt::Display) {
        Ru => "sendspin: сервер подключён: {name} ({id})",
        En => "sendspin: server connected: {name} ({id})"
    }
}
