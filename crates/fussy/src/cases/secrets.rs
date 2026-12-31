//! Who asks for a password when a network or a program needs one. `fussy` plays NetworkManager and
//! polkit, so no real password is needed: type anything.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use zbus::message::Header;
use zbus::zvariant::{ObjectPath, OwnedValue, Value};

use crate::bus::{Bus, Later, Place};
use crate::case::{Case, Group, Need, Outcome, Stop};
use crate::cases::machine::play_logind;
use crate::client::Way;
use crate::record::Record;
use crate::stage::Stage;

pub static WIFI: Case = Case {
    name: "wifi-password",
    group: Group::System,
    title: "A Wi-Fi that wants its password",
    to_do: "Type anything with eight letters or more, twice. Not your own password.",
    expect: "The desktop asks, says the second time that it was wrong, and takes its question back the third time.",
    needs: &[Need::MadeUpSystem],
    changes: None,
    run: wifi,
};

pub static VPN: Case = Case {
    name: "vpn-secrets",
    group: Group::System,
    title: "A VPN that wants a password",
    to_do: "Type anything. Not your own password.",
    expect: "The desktop asks for the password of that VPN.",
    needs: &[Need::MadeUpSystem],
    changes: None,
    run: vpn,
};

pub static ADMIN: Case = Case {
    name: "admin-password",
    group: Group::System,
    title: "A program wants an administrator",
    to_do: "Press Cancel in the dialog. Do not type your password.",
    expect: "The desktop asks and says what for. The second question goes away by itself.",
    needs: &[Need::MadeUpSystem],
    changes: None,
    run: admin,
};

/// The programs that offered to ask, by their address on the bus.
#[derive(Clone, Default)]
struct Agents(Arc<Mutex<Vec<(String, String)>>>);

impl Agents {
    fn add(&self, header: &Header<'_>, path: &str) {
        let who = header.sender().map(ToString::to_string).unwrap_or_default();
        self.all().push((who, path.to_owned()));
    }

    fn drop_all_of(&self, header: &Header<'_>) {
        let who = header.sender().map(ToString::to_string).unwrap_or_default();
        self.all().retain(|(of, _)| *of != who);
    }

    fn all(&self) -> std::sync::MutexGuard<'_, Vec<(String, String)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Who has offered to ask has to be there until the case is over.
fn gone(stop: Stop) -> Stop {
    match stop {
        Stop::NotOffered(_) => Stop::Failed("Who asks for passwords is gone.".into()),
        other => other,
    }
}

// ---- NetworkManager ---------------------------------------------------------------------------

const NETWORKS: &str = "org.freedesktop.NetworkManager";
const NETWORKS_AT: &str = "/org/freedesktop/NetworkManager";
const SECRET_AGENT: &str = "org.freedesktop.NetworkManager.SecretAgent";
const SECRET_AGENT_AT: &str = "/org/freedesktop/NetworkManager/SecretAgent";
const CONNECTION: &str = "/org/freedesktop/NetworkManager/Settings/1";
/// `NMSecretAgentGetSecretsFlags`
const MAY_ASK: u32 = 1;
const ASK_AGAIN: u32 = 2;
const BY_A_PERSON: u32 = 4;

struct AgentManager(Record, Agents);

#[zbus::interface(name = "org.freedesktop.NetworkManager.AgentManager")]
impl AgentManager {
    fn register(&self, #[zbus(header)] header: Header<'_>, name: &str) {
        self.0
            .line(Way::Came, "D-Bus", "AgentManager.Register", name);
        self.1.add(&header, SECRET_AGENT_AT);
    }
    fn register_with_capabilities(
        &self,
        #[zbus(header)] header: Header<'_>,
        name: &str,
        _can: u32,
    ) {
        self.register(header, name);
    }
    fn unregister(&self, #[zbus(header)] header: Header<'_>) {
        self.1.drop_all_of(&header);
    }
}

/// The little of NetworkManager that a desktop asks for at once.
struct Networks;

#[zbus::interface(name = "org.freedesktop.NetworkManager")]
impl Networks {
    fn get_devices(&self) -> Vec<ObjectPath<'_>> {
        Vec::new()
    }
    fn get_all_devices(&self) -> Vec<ObjectPath<'_>> {
        Vec::new()
    }
    #[zbus(property)]
    fn version(&self) -> &str {
        "1.50.0"
    }
    #[zbus(property)]
    fn state(&self) -> u32 {
        // Connecting.
        40
    }
    #[zbus(property)]
    fn connectivity(&self) -> u32 {
        1
    }
    #[zbus(property)]
    fn networking_enabled(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn wireless_enabled(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn active_connections(&self) -> Vec<ObjectPath<'_>> {
        Vec::new()
    }
    #[zbus(property)]
    fn devices(&self) -> Vec<ObjectPath<'_>> {
        Vec::new()
    }
}

type Settings = HashMap<String, HashMap<String, OwnedValue>>;

fn owned<'a>(value: impl Into<Value<'a>>) -> OwnedValue {
    // Only a file descriptor cannot be copied.
    value.into().try_to_owned().expect("no descriptors")
}

fn section<const N: usize>(all: [(&str, OwnedValue); N]) -> HashMap<String, OwnedValue> {
    all.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()
}

/// NetworkManager on the bus, and the address of who asks for passwords.
fn networks(s: &mut Stage) -> Outcome<(Bus, Vec<(String, String)>)> {
    let bus = s.system_bus()?;
    let agents = Agents::default();
    let at = format!("{NETWORKS_AT}/AgentManager");
    bus.serve(&at, AgentManager(s.record.clone(), agents.clone()))?;
    bus.serve(NETWORKS_AT, Networks)?;
    // One program often asks for both kinds of passwords, and leaves when it cannot do the other.
    play_polkit(&bus, &s.record)?;
    bus.own(NETWORKS)?;
    s.need("Nobody here offers to ask for passwords.", |_| {
        !agents.all().is_empty()
    })?;
    // Another one may come right after the first.
    s.pump_until(std::time::Duration::from_millis(300), |_| false)?;
    let all = agents.all().clone();
    s.note(format!("{} offered", all.len()));
    Ok((bus, all))
}

/// Ask everybody who offered, as NetworkManager does: one after the other until one answers.
struct Question<'a> {
    bus: &'a Bus,
    agents: &'a [(String, String)],
    settings: Settings,
    section: &'static str,
    flags: u32,
    hints: Vec<String>,
}

impl Question<'_> {
    fn send(&self, agent: &(String, String)) -> Later {
        let settings: Settings = self
            .settings
            .iter()
            .map(|(k, v)| {
                let copy = v
                    .iter()
                    .filter_map(|(k, v)| Some((k.clone(), v.try_clone().ok()?)));
                (k.clone(), copy.collect())
            })
            .collect();
        let of = ObjectPath::from_static_str_unchecked(CONNECTION);
        let body = (settings, of, self.section, self.hints.clone(), self.flags);
        let place = Place(&agent.0, &agent.1, SECRET_AGENT);
        self.bus.call_later(place, "GetSecrets", body)
    }

    /// The answer of the first who has one, and never what is in it.
    fn ask(&self, s: &mut Stage, what: &str) -> Outcome<Option<Settings>> {
        if s.options.person.is_zero() {
            return Err(Stop::NeedsPerson(what.to_owned()));
        }
        for agent in self.agents {
            let answer = self.send(agent);
            s.by_person(what, "NetworkManager gets an answer", |_| {
                answer.get().is_some()
            })?;
            match answer.get() {
                Some(Ok(message)) => return Ok(message.body().deserialize().ok()),
                Some(Err(why)) if why.contains("NotAuthorized") => {
                    return Err(Stop::NotOffered(
                        "This desktop only trusts a NetworkManager that runs as root.".into(),
                    ));
                }
                _ => {}
            }
        }
        Ok(None)
    }
}

fn wifi(s: &mut Stage) -> Outcome {
    const SECURITY: &str = "802-11-wireless-security";
    let (bus, agents) = networks(s)?;
    let name = "Fussy network";
    let settings = Settings::from([
        (
            "connection".to_owned(),
            section([
                ("id", owned(name)),
                ("uuid", owned("6f755b7c-0000-4000-8000-667573737901")),
                ("type", owned("802-11-wireless")),
            ]),
        ),
        (
            "802-11-wireless".to_owned(),
            section([
                ("ssid", owned(name.as_bytes().to_vec())),
                ("mode", owned("infrastructure")),
                ("security", owned(SECURITY)),
            ]),
        ),
        (
            SECURITY.to_owned(),
            section([("key-mgmt", owned("wpa-psk"))]),
        ),
    ]);
    let mut question = Question {
        bus: &bus,
        agents: &agents,
        settings,
        section: SECURITY,
        flags: MAY_ASK | BY_A_PERSON,
        hints: Vec::new(),
    };
    let has = |of: &Option<Settings>| {
        let key = of.as_ref().and_then(|a| a.get(SECURITY)?.get("psk"));
        let key = key.and_then(|k| <&str>::try_from(k).ok());
        key.is_some_and(|k| k.len() >= 8)
    };
    let ask = "Type any password with eight letters for \"Fussy network\". Not your own.";
    let first = question.ask(s, ask)?;
    s.check("It is a password of the right form", has(&first))?;
    question.flags = MAY_ASK | BY_A_PERSON | ASK_AGAIN;
    let ask = "That was wrong. Look whether the desktop says so, and type another one.";
    let second = question.ask(s, ask)?;
    s.check("It asks again when the password was wrong", has(&second))?;

    // The network is gone while somebody types.
    let waiting: Vec<Later> = agents.iter().map(|a| question.send(a)).collect();
    s.pump_until(std::time::Duration::from_secs(1), |_| false)?;
    for (who, path) in &agents {
        let of = ObjectPath::from_static_str_unchecked(CONNECTION);
        bus.call(
            Place(who, path, SECRET_AGENT),
            "CancelGetSecrets",
            &(of, SECURITY),
        )
        .map_err(gone)?;
    }
    s.expect("The question goes when the network is gone", |_| {
        waiting.iter().all(|w| w.get().is_some())
    })
}

fn vpn(s: &mut Stage) -> Outcome {
    let (bus, agents) = networks(s)?;
    let data = HashMap::from([
        ("remote", "vpn.example.org"),
        ("connection-type", "password"),
        ("username", "somebody"),
        ("password-flags", "2"),
    ]);
    let settings = Settings::from([
        (
            "connection".to_owned(),
            section([
                ("id", owned("Fussy VPN")),
                ("uuid", owned("6f755b7c-0000-4000-8000-667573737902")),
                ("type", owned("vpn")),
            ]),
        ),
        (
            "vpn".to_owned(),
            section([
                (
                    "service-type",
                    owned("org.freedesktop.NetworkManager.openvpn"),
                ),
                ("data", owned(data)),
            ]),
        ),
    ]);
    let question = Question {
        bus: &bus,
        agents: &agents,
        settings,
        section: "vpn",
        flags: MAY_ASK | BY_A_PERSON,
        hints: vec!["password".to_owned()],
    };
    let ask = "Type any password for \"Fussy VPN\". Not your own.";
    let answer = question.ask(s, ask)?;
    let secrets = answer.as_ref().and_then(|a| a.get("vpn")?.get("secrets"));
    let secrets = secrets.and_then(|v| v.try_clone().ok());
    let secrets = secrets.and_then(|v| HashMap::<String, String>::try_from(v).ok());
    s.check(
        "It is the password that the VPN wants",
        secrets.is_some_and(|all| all.get("password").is_some_and(|p| !p.is_empty())),
    )
}

// ---- polkit -----------------------------------------------------------------------------------

const POLKIT: &str = "org.freedesktop.PolicyKit1";
const POLKIT_AT: &str = "/org/freedesktop/PolicyKit1/Authority";
const POLKIT_AGENT: &str = "org.freedesktop.PolicyKit1.AuthenticationAgent";

type Subject = (String, HashMap<String, OwnedValue>);

struct Authority(Record, Agents);

#[zbus::interface(name = "org.freedesktop.PolicyKit1.Authority")]
impl Authority {
    fn register_authentication_agent(
        &self,
        #[zbus(header)] header: Header<'_>,
        _subject: Subject,
        _language: &str,
        path: &str,
    ) {
        let what = "Authority.RegisterAuthenticationAgent";
        self.0.line(Way::Came, "D-Bus", what, path);
        self.1.add(&header, path);
    }
    fn register_authentication_agent_with_options(
        &self,
        #[zbus(header)] header: Header<'_>,
        subject: Subject,
        language: &str,
        path: &str,
        _options: HashMap<String, OwnedValue>,
    ) {
        self.register_authentication_agent(header, subject, language, path);
    }
    fn unregister_authentication_agent(
        &self,
        #[zbus(header)] header: Header<'_>,
        _subject: Subject,
        _path: &str,
    ) {
        self.1.drop_all_of(&header);
    }
    #[zbus(property)]
    fn backend_name(&self) -> &str {
        "fussy"
    }
    #[zbus(property)]
    fn backend_version(&self) -> &str {
        "1"
    }
    #[zbus(property)]
    fn backend_features(&self) -> u32 {
        0
    }
}

/// Be polkit, and logind, which says what session the one who asks is in.
fn play_polkit(bus: &Bus, record: &Record) -> Outcome<Agents> {
    let agents = Agents::default();
    play_logind(bus, record)?;
    bus.serve(POLKIT_AT, Authority(record.clone(), agents.clone()))?;
    bus.own(POLKIT)?;
    Ok(agents)
}

fn admin(s: &mut Stage) -> Outcome {
    let bus = s.system_bus()?;
    let agents = play_polkit(&bus, &s.record)?;
    s.need("Nobody here offers to ask an administrator.", |_| {
        !agents.all().is_empty()
    })?;
    let (who, path) = agents.all()[0].clone();
    let agent = Place(&who, &path, POLKIT_AGENT);
    // SAFETY: it only reads a number of this process, and cannot fail.
    let user = unsafe { libc::getuid() };
    let ask = |cookie: &'static str| {
        let details = HashMap::from([("program", "/usr/bin/fussy")]);
        let person = ("unix-user", section([("uid", owned(user))]));
        let body = (
            "org.meros.fussy.try",
            "fussy wants to do nothing at all, to see how you are asked",
            "dialog-password",
            details,
            cookie,
            vec![person],
        );
        bus.call_later(agent, "BeginAuthentication", body)
    };
    if s.options.person.is_zero() {
        return Err(Stop::NeedsPerson("Press Cancel in the dialog.".into()));
    }
    let first = ask("fussy-1");
    s.by_person(
        "Press Cancel in the dialog. Do not type your password.",
        "The program gets an answer",
        |_| first.get().is_some(),
    )?;
    s.check("It is a no", first.get().is_some_and(|a| a.is_err()))?;
    let second = ask("fussy-2");
    s.pump_until(std::time::Duration::from_secs(1), |_| false)?;
    s.check(
        "The next question waits for somebody",
        second.get().is_none(),
    )?;
    bus.call(agent, "CancelAuthentication", &"fussy-2")
        .map_err(gone)?;
    s.expect("It goes when the program does not want it any more", |_| {
        second.get().is_some()
    })
}
