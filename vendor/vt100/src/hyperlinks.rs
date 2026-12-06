use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

const MAX_HYPERLINKS: usize = 1024;

#[derive(Default)]
struct Hyperlinks {
    ids: HashMap<String, u16>,
    uris: Vec<String>,
}

fn hyperlinks() -> &'static Mutex<Hyperlinks> {
    static HYPERLINKS: OnceLock<Mutex<Hyperlinks>> = OnceLock::new();
    HYPERLINKS.get_or_init(|| Mutex::new(Hyperlinks::default()))
}

pub(crate) fn intern(uri: &str) -> u16 {
    if uri.is_empty() {
        return 0;
    }
    let mut links = hyperlinks().lock().unwrap();
    if let Some(id) = links.ids.get(uri) {
        return *id;
    }
    if links.uris.len() >= MAX_HYPERLINKS || links.uris.len() >= usize::from(u16::MAX) {
        return 0;
    }
    let id = u16::try_from(links.uris.len() + 1).unwrap();
    links.ids.insert(uri.to_owned(), id);
    links.uris.push(uri.to_owned());
    id
}

pub(crate) fn write_escape(contents: &mut Vec<u8>, id: u16) {
    let links = hyperlinks().lock().unwrap();
    let Some(uri) = links
        .uris
        .get(usize::from(id.saturating_sub(1)))
        .filter(|_| id != 0)
    else {
        return;
    };
    contents.extend_from_slice(b"\x1b]8;;");
    contents.extend_from_slice(uri.as_bytes());
    contents.extend_from_slice(b"\x1b\\");
}

#[cfg(test)]
pub(crate) fn uri(id: u16) -> Option<String> {
    if id == 0 {
        return None;
    }
    hyperlinks()
        .lock()
        .unwrap()
        .uris
        .get(usize::from(id - 1))
        .cloned()
}
