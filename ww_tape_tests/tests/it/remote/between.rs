//! What comes between a look for bytes and the ask for those not found. A hook of the folder runs at exactly that moment
//! on the reader's thread, and the home's gate lets the bytes come in it.

use std::collections::VecDeque;
use std::ops::Range;
use std::path::Path;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};

use ww_tape_remote::{
    BlockCache, News, RANGES_MAX, Reading, RemoteError, RemoteFile, RemoteFolder, RemoteOptions,
};

use super::home::Home;
use super::ranges::{Many, awaited, part, read};
use super::{BLOCK, LONG, ROOMY, WAIT, entries, options, remove, same, scratch, small};

/// In the first block.
const FIRST: Range<u64> = 100..300;

/// The first block, whole.
const FIRST_BLOCK: Range<u64> = 0..BLOCK;

/// What happens at one moment between a look and its ask.
type Step = Box<dyn FnOnce() + Send>;

/// A folder with one thread that fetches, its home behind a gate, and what it was told of bytes that came.
struct Scene {
    home: Home,
    link: Many,
    folder: RemoteFolder,
    came: Arc<Mutex<Receiver<()>>>,
}

impl Scene {
    fn new(dir: &Path, bytes: &[u8]) -> Self {
        let home = Home::of("a", bytes);
        home.shut();
        let link = Many::new(&home, RANGES_MAX);
        let (tell, came) = channel();
        let options = RemoteOptions {
            on_news: Some(Arc::new(move |news| {
                if matches!(news, News::Arrived(_)) {
                    tell.send(()).ok();
                }
            })),
            ..options(1)
        };
        let cache = BlockCache::open(dir, ROOMY).unwrap();
        Self {
            home,
            folder: RemoteFolder::open(link.clone(), &cache, options).unwrap(),
            link,
            came: Arc::new(Mutex::new(came)),
        }
    }

    fn file(&self, reading: Reading) -> RemoteFile {
        self.folder.file("a", reading).unwrap()
    }

    /// Let the fetches that start in the first block through, wait until one brought its bytes, and shut the gate.
    fn bring_first(&self) -> Step {
        let (home, came) = (self.home.clone(), self.came.clone());
        Box::new(move || {
            home.let_through(0);
            came.lock().unwrap().recv_timeout(LONG).unwrap();
            home.shut();
        })
    }

    /// Run one of `steps` between each look and its ask from now on; gives those not run yet.
    fn between(&self, steps: impl IntoIterator<Item = Step>) -> Arc<Mutex<VecDeque<Step>>> {
        let steps: VecDeque<Step> = steps.into_iter().collect();
        let steps = Arc::new(Mutex::new(steps));
        let left = steps.clone();
        self.folder.set_before_ask(Some(Arc::new(move || {
            let step = left.lock().unwrap().pop_front();
            if let Some(step) = step {
                step();
            }
        })));
        steps
    }
}

/// A read that does not wait gives bytes that came after its look, be it as an exact range or as a block.
#[test]
fn a_present_read_gives_what_came_after_its_look() {
    let bytes = small(100);
    for as_block in [false, true] {
        let dir = scratch("remote_between_present");
        let scene = Scene::new(&dir, &bytes);
        let view = scene.folder.view();
        let file = scene.file(Reading::Present(view.clone()));
        let fetched = if as_block {
            assert!(!file.ask(&view, FIRST).unwrap());
            0..BLOCK
        } else {
            assert!(!file.ask_ranges(&view, &[FIRST]).unwrap());
            FIRST
        };
        scene.between([scene.bring_first()]);
        let got = read(&file, &FIRST);
        same(&got.unwrap(), &part(&bytes, &FIRST), "came after the look");
        assert_eq!(awaited(&scene.folder), 0, "nothing more is asked for");
        assert_eq!(scene.link.requests(), [vec![fetched]]);
        drop((file, view, scene));
        remove(&dir);
    }
}

/// A read that waits asks for no block of a range that came after its look, while it waits for another one.
#[test]
fn a_waiting_read_asks_for_no_block_of_a_range_that_came() {
    let bytes = small(101);
    let dir = scratch("remote_between_wait");
    let scene = Scene::new(&dir, &bytes);
    let view = scene.folder.view();
    let file = scene.file(WAIT);
    let (one, two) = (BLOCK - 100..BLOCK, BLOCK..BLOCK + 100);
    file.ask_ranges(&view, std::slice::from_ref(&one)).unwrap();
    // under way, so the second goes in a request of its own
    scene.home.wait_asked(1);
    file.ask_ranges(&view, std::slice::from_ref(&two)).unwrap();
    let (folder, home) = (scene.folder.clone(), scene.home.clone());
    let second = Box::new(move || {
        assert_eq!(awaited(&folder), 100, "the second range alone");
        home.open_gate();
    });
    let left = scene.between([scene.bring_first(), second]);
    let both = one.start..two.end;
    same(&read(&file, &both).unwrap(), &part(&bytes, &both), "both");
    assert!(left.lock().unwrap().is_empty(), "it asked twice");
    assert_eq!(scene.link.requests(), [vec![one], vec![two]]);
    drop((file, view, scene));
    remove(&dir);
}

/// Both asks say that bytes are here which came after their look, as a block or as a range, and fetch nothing for them.
#[test]
fn an_ask_says_that_what_came_after_its_look_is_here() {
    let bytes = small(102);
    for (as_block, ask_block) in [(false, false), (false, true), (true, false), (true, true)] {
        let dir = scratch("remote_between_ask");
        let scene = Scene::new(&dir, &bytes);
        let view = scene.folder.view();
        let file = scene.file(WAIT);
        let ask = |block: bool| {
            if block {
                file.ask(&view, FIRST).unwrap()
            } else {
                file.ask_ranges(&view, &[FIRST]).unwrap()
            }
        };
        assert!(!ask(as_block));
        scene.home.wait_asked(1);
        scene.between([scene.bring_first()]);
        let what = format!("came as a block: {as_block}, asked for as one: {ask_block}");
        assert!(ask(ask_block), "{what}");
        assert_eq!(awaited(&scene.folder), 0, "{what}");
        assert_eq!(scene.link.requests().len(), 1, "{what}");
        drop((file, view, scene));
        remove(&dir);
    }
}

/// A range that came after the look and was cut off the disk by another process is looked for once more, then asked
/// for: neither a loop nor a wait for what nobody asked for.
#[test]
fn a_range_that_came_and_does_not_read_is_asked_for() {
    let bytes = small(103);
    for waits in [false, true] {
        let dir = scratch("remote_between_cut");
        let scene = Scene::new(&dir, &bytes);
        let view = scene.folder.view();
        let present = Reading::Present(view.clone());
        let file = scene.file(if waits { WAIT } else { present });
        file.ask_ranges(&view, &[FIRST]).unwrap();
        let bring = scene.bring_first();
        let blocks = entries(&dir)[0].join("blocks");
        let bring_and_cut = Box::new(move || {
            bring();
            let blocks = std::fs::File::options().write(true).open(blocks).unwrap();
            blocks.set_len(0).unwrap();
        });
        let (folder, home) = (scene.folder.clone(), scene.home.clone());
        let second = Box::new(move || {
            assert_eq!(awaited(&folder), 0, "read again before it is asked for");
            if waits {
                home.open_gate();
            }
        });
        let left = scene.between([bring_and_cut as Step, second]);
        if !waits {
            let got = read(&file, &FIRST);
            assert!(matches!(got, Err(RemoteError::NotHere { .. })), "{got:?}");
            assert_eq!(awaited(&scene.folder), BLOCK, "asked for");
            scene.bring_first()();
        }
        same(&read(&file, &FIRST).unwrap(), &part(&bytes, &FIRST), "anew");
        assert!(left.lock().unwrap().is_empty(), "looked for once more");
        assert_eq!(scene.link.requests(), [vec![FIRST], vec![FIRST_BLOCK]]);
        drop((file, view, scene));
        remove(&dir);
    }
}
