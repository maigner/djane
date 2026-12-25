//! The names MIDI ports go by.

/// The name of a port as djane shows it, remembers it and finds it again,
/// made from the name the MIDI system gives.
///
/// On macOS that is the same name. On Linux the system's name is
/// "M4:M4 MIDI 1 36:0": the name of the client the port belongs to, the
/// port's own name, and their numbers. The numbers depend on what else was
/// plugged in first, so a port chosen by them would not be found again
/// another day; the port's own name ("M4 MIDI 1") is what is kept.
pub fn port_name(system_name: &str) -> String {
    if cfg!(target_os = "linux") { alsa_port(system_name).to_string() } else { system_name.to_string() }
}

/// The port's own name out of "client:port 36:0". A name of another form
/// is left as it is.
fn alsa_port(name: &str) -> &str {
    let Some((named, numbers)) = name.rsplit_once(' ') else {
        return name;
    };
    let is_number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !numbers.split_once(':').is_some_and(|(client, port)| is_number(client) && is_number(port)) {
        return name;
    }
    let named = named.trim_end();
    match named.split_once(':') {
        Some((client, port)) if port.trim().is_empty() => client,
        Some((_client, port)) => port.trim_start(),
        None => named,
    }
}

#[cfg(test)]
mod tests {
    use super::alsa_port;

    #[test]
    fn the_ports_own_name_is_kept() {
        assert_eq!(alsa_port("M4:M4 MIDI 1 36:0"), "M4 MIDI 1");
        assert_eq!(alsa_port("Midi Through:Midi Through Port-0 14:0"), "Midi Through Port-0");
        assert_eq!(alsa_port("Virtual Raw MIDI 0-0:VirMIDI 0-0      16:0"), "VirMIDI 0-0");
        assert_eq!(alsa_port("djane clock:djane-clock 130:1"), "djane-clock");
        // A colon in the port's own name belongs to it.
        assert_eq!(alsa_port("Synth:Out: left 128:0"), "Out: left");
    }

    #[test]
    fn other_names_are_left_as_they_are() {
        assert_eq!(alsa_port("KP3 PAD"), "KP3 PAD");
        assert_eq!(alsa_port("M4"), "M4");
        assert_eq!(alsa_port("IAC Driver Bus 1"), "IAC Driver Bus 1");
        assert_eq!(alsa_port(""), "");
        // No name of its own: the client's.
        assert_eq!(alsa_port("M4: 36:0"), "M4");
        assert_eq!(alsa_port("M4 36:0"), "M4");
    }
}
