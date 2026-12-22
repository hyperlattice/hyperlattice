//! The local daemon owns its keys, roster, presence and encrypted peer streams.
use crate::protocol::{Call, HubStatus};
use crate::server::{self, Home, Origin, Shared};
use crate::wire::Wire;
use hl_core::{Machine, MachineId, Role};
use hl_hub::client::{Client, Event, Management, Stream};
use hl_hub::keys::Identity;
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{Semaphore, watch};
use tokio::time::{sleep, timeout};

pub struct Hub {
    identity: Arc<Identity>,
    current: watch::Sender<Option<Arc<Client>>>,
    online: Mutex<Vec<MachineId>>,
    writer: tokio::sync::Mutex<()>,
}
impl Hub {
    pub fn load(home: &Home) -> Result<Self, String> {
        let path = home.folder().join("identity");
        let identity = Arc::new(match std::fs::read_to_string(&path) {
            Ok(data) => Identity::from_text(&data).ok_or("invalid daemon identity")?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let identity = Identity::generate();
                server::write_private(&path, identity.to_text().as_bytes())
                    .map_err(|e| e.to_string())?;
                identity
            }
            Err(e) => return Err(e.to_string()),
        });
        let client = Client::load(&home.folder().join("membership"), identity.clone())
            .map_err(|e| e.to_string())?
            .map(Arc::new);
        Ok(Self {
            identity,
            current: watch::channel(client).0,
            online: Mutex::default(),
            writer: tokio::sync::Mutex::new(()),
        })
    }
    pub fn machine(&self) -> MachineId {
        self.identity.machine()
    }
    fn client(&self) -> Option<Arc<Client>> {
        self.current.borrow().clone()
    }
    fn online(&self) -> std::sync::MutexGuard<'_, Vec<MachineId>> {
        self.online.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn status(&self) -> Option<HubStatus> {
        self.client().map(|c| HubStatus {
            address: c.address.to_string(),
            organization: c.name(),
            connected: self.online().contains(&self.machine()),
        })
    }
}
pub fn role(shared: &Shared, machine: MachineId) -> Option<Role> {
    let client = shared.hub.client()?;
    client.role(shared.machine)?;
    client.role(machine)
}
pub fn members(shared: &Shared) -> Vec<Machine> {
    let Some(client) = shared.hub.client() else {
        return Vec::new();
    };
    if client.role(shared.machine).is_none() {
        return Vec::new();
    }
    client
        .members(&shared.hub.online())
        .into_iter()
        .filter(|m| m.machine != shared.machine)
        .map(|m| Machine {
            id: m.machine,
            name: m.name,
            owner: Some(m.person),
            online: m.online,
            last_seen: None,
            agents: Vec::new(),
        })
        .collect()
}

pub fn start(shared: &Arc<Shared>) {
    let mut current = shared.hub.current.subscribe();
    let shared = shared.clone();
    tokio::spawn(async move {
        loop {
            let active = current.borrow_and_update().clone();
            if let Some(client) = active {
                tokio::select! {
                    _=current.changed()=>{}
                    ()=maintain(&shared,&client)=>{}
                }
            } else if current.changed().await.is_err() {
                return;
            }
        }
    });
}
async fn maintain(shared: &Arc<Shared>, client: &Arc<Client>) {
    let mut updates = client.subscribe();
    let slots = Arc::new(Semaphore::new(64));
    let mut delay = 1;
    while client.role(shared.machine).is_some() {
        if let Ok(Ok(mut presence)) = timeout(Duration::from_secs(20), client.stay()).await {
            loop {
                tokio::select! {
                    _=updates.changed()=>{
                        crate::peers::members_changed(shared);
                        if client.role(shared.machine).is_none(){break}
                    }
                    event=client.next(&mut presence)=>match event{
                        Ok(Event::Online(ids))=>{
                            delay=1;
                            *shared.hub.online()=ids;
                            crate::peers::members_changed(shared);
                        }
                        Ok(Event::Updated)=>crate::peers::members_changed(shared),
                        Ok(Event::Call(member,call))=>{
                            let Ok(slot)=slots.clone().try_acquire_owned() else {continue};
                            let shared=shared.clone();
                            let client=client.clone();
                            tokio::spawn(async move{
                                let _slot=slot;
                                if let Ok(stream)=client.stream(member,Some(call),1024*1024).await{
                                    server::session(wire(stream),shared,Origin::Member(member)).await;
                                }
                            });
                        }
                        Err(_)=>break
                    }
                }
            }
        }
        shared.hub.online().clear();
        crate::peers::members_changed(shared);
        sleep(Duration::from_secs(delay)).await;
        delay = (delay * 2).min(30);
    }
    std::future::pending::<()>().await;
}
fn wire(stream: Stream) -> Wire {
    Wire {
        incoming: stream.incoming,
        outgoing: stream.outgoing,
    }
}
pub async fn dial(shared: &Arc<Shared>, member: MachineId) -> Result<Wire, String> {
    let client = shared.hub.client().ok_or("no hub membership")?;
    client
        .stream(member, None, 256 * 1024 * 1024)
        .await
        .map(wire)
        .map_err(|e| e.to_string())
}

pub async fn answer(shared: &Arc<Shared>, call: Call) -> Result<Value, String> {
    if matches!(call, Call::Hub) {
        return Ok(json!(shared.hub.status()));
    }
    let _writer = shared.hub.writer.lock().await;
    timeout(Duration::from_secs(60), change(shared, call))
        .await
        .map_err(|_| "hub request timed out")?
}
async fn change(shared: &Arc<Shared>, call: Call) -> Result<Value, String> {
    let hub = &shared.hub;
    let path = shared.home.folder().join("membership");
    let client = hub.client();
    if matches!(call, Call::LeaveHub) {
        if let Some(client) = client {
            if client.role(shared.machine).is_some() {
                match client
                    .manage(Management::RemoveMachine {
                        machine: shared.machine,
                    })
                    .await
                {
                    Ok(_) | Err(hl_hub::client::Error::Refused(hl_hub::Refusal::NotMember)) => {}
                    Err(error) => return Err(error.to_string()),
                }
            }
            client.forget().map_err(|e| e.to_string())?;
            hub.current.send_replace(None);
            hub.online().clear();
            crate::peers::members_changed(shared);
        }
        return Ok(Value::Null);
    }
    if let Some(client) = client {
        return match call {
            Call::ManageHub {
                request: Management::Members,
            } => Ok(json!(client.members(&hub.online()))),
            Call::ManageHub { request } if !matches!(request, Management::Create { .. }) => {
                let link = client.manage(request).await.map_err(|e| e.to_string())?;
                crate::peers::members_changed(shared);
                Ok(link.map_or(Value::Null, |link| {
                    Value::String(link.to_text().to_string())
                }))
            }
            _ => Err("leave the current organization first".into()),
        };
    }
    if shared.machine != hub.machine() {
        return Err("this daemon's existing machine ID does not match its hub identity".into());
    }
    let machine = shared.machine();
    let person = machine.owner.as_deref().unwrap_or(&machine.name);
    let client = match call {
        Call::JoinHub { link } => {
            Client::join(
                path,
                hub.identity.clone(),
                link.parse()?,
                person,
                &machine.name,
            )
            .await
        }
        Call::ManageHub {
            request:
                Management::Create {
                    address,
                    name,
                    token,
                },
        } => {
            Client::create(
                path,
                hub.identity.clone(),
                address,
                &name,
                token,
                person,
                &machine.name,
            )
            .await
        }
        _ => return Err("join an organization first".into()),
    }
    .map_err(|e| e.to_string())?;
    hub.current.send_replace(Some(Arc::new(client)));
    crate::peers::members_changed(shared);
    Ok(json!(hub.status()))
}
