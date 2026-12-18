//! The stand-in every test raises apps with: no test may bring an app
//! forward on the machine it runs on. Not `cfg(test)`, so the crate's
//! integration tests can build a desktop over it too.
use super::raise::Raiser;
use std::sync::Mutex;

/// A [`Raiser`] over a list of "running" bundle identifiers, which records
/// every app it was asked to raise and can be told to refuse.
#[derive(Debug, Default)]
pub struct FakeRaiser {
    running: Vec<String>,
    refusal: Option<String>,
    raised: Mutex<Vec<String>>,
    link_refusal: Option<String>,
    opened: Mutex<Vec<String>>,
    typing: bool,
    not_ready: Option<&'static str>,
    typed: Mutex<Vec<(String, String)>>,
}

impl FakeRaiser {
    #[must_use]
    pub fn new() -> FakeRaiser {
        FakeRaiser::default()
    }

    /// `app` counts as running.
    #[must_use]
    pub fn with_running(mut self, app: &str) -> FakeRaiser {
        self.running.push(app.to_string());
        self
    }

    /// Every raise is refused with `why`.
    #[must_use]
    pub fn refusing(mut self, why: &str) -> FakeRaiser {
        self.refusal = Some(why.to_string());
        self
    }

    /// This raiser types into apps, as the Windows one does.
    #[must_use]
    pub fn typing(mut self) -> FakeRaiser {
        self.typing = true;
        self
    }

    /// What `type_into` was asked to type, as `(app, line)`, in order.
    /// A desktop that types but may not right now, for `why`.
    #[must_use]
    pub fn not_ready(mut self, why: &'static str) -> FakeRaiser {
        self.not_ready = Some(why);
        self
    }

    #[must_use]
    pub fn typed(&self) -> Vec<(String, String)> {
        self.typed.lock().map(|t| t.clone()).unwrap_or_default()
    }

    /// Every link is refused with `why`.
    #[must_use]
    pub fn refusing_links(mut self, why: &str) -> FakeRaiser {
        self.link_refusal = Some(why.to_string());
        self
    }

    /// The links `open` was asked for, in order.
    #[must_use]
    pub fn opened(&self) -> Vec<String> {
        self.opened.lock().map(|o| o.clone()).unwrap_or_default()
    }

    /// The apps `raise` was asked for, in order.
    #[must_use]
    pub fn raised(&self) -> Vec<String> {
        self.raised.lock().map(|r| r.clone()).unwrap_or_default()
    }
}

impl Raiser for FakeRaiser {
    fn running(&self, app: &str) -> bool {
        self.running.iter().any(|running| running == app)
    }

    fn raise(&self, app: &str) -> Result<(), String> {
        if let Ok(mut raised) = self.raised.lock() {
            raised.push(app.to_string());
        }
        match &self.refusal {
            Some(why) => Err(why.clone()),
            None => Ok(()),
        }
    }

    fn open(&self, link: &str) -> Result<(), String> {
        if let Ok(mut opened) = self.opened.lock() {
            opened.push(link.to_string());
        }
        match &self.link_refusal {
            Some(why) => Err(why.clone()),
            None => Ok(()),
        }
    }

    fn types(&self) -> bool {
        self.typing
    }

    fn type_ready(&self) -> Result<(), &'static str> {
        match self.not_ready {
            Some(why) => Err(why),
            None => Ok(()),
        }
    }

    fn type_into(&self, app: &str, line: &str) -> Result<(), String> {
        if !self.typing {
            return Err("this fake does not type".into());
        }
        if let Ok(mut typed) = self.typed.lock() {
            typed.push((app.to_string(), line.to_string()));
        }
        Ok(())
    }

    fn name(&self) -> &'static str {
        "fake"
    }
}
