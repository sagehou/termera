// SPDX-License-Identifier: GPL-3.0-only

use std::{cell::RefCell, rc::Rc};

use slint::ComponentHandle;
use termera_core::domain::{Error, HostKeyStore, SshEndpoint, SshFingerprint};
use termera_protocols::ssh::format_fingerprint;

use super::{Gui, Shell, ShellWindow, TrustedRow, model, ssh_address};

type Pin = (SshEndpoint, SshFingerprint);

fn row((host, key): &Pin) -> TrustedRow {
    let port = std::num::NonZeroU16::new(host.port()).expect("validated endpoint");
    TrustedRow {
        endpoint: ssh_address(host.host(), port).into(),
        fingerprint: format_fingerprint(*key).into(),
    }
}

pub(super) fn bind(window: &ShellWindow, state: &Gui) {
    let (store, owner) = {
        let shell = state.borrow();
        (shell.store.clone(), shell.owner)
    };
    let weak = window.as_weak();
    let saved = Rc::new(RefCell::new(Vec::<Pin>::new()));
    window.on_trust_request(move |index, endpoint, fingerprint| {
        let Some(window) = weak.upgrade() else { return };
        if window.get_page() != 3 || window.get_trust_busy() || window.get_ssh_login_open() {
            return;
        }
        let remove = if index == -1 {
            None
        } else {
            let Some(pin) = saved.borrow().get(index as usize).cloned() else {
                return;
            };
            let entry = row(&pin);
            if entry.endpoint != endpoint || entry.fingerprint != fingerprint {
                return;
            }
            Some(pin)
        };
        window.set_trust_busy(true);
        window.set_trust_error(0);
        window.set_trust_rows(Default::default());
        saved.borrow_mut().clear();
        let weak = weak.clone();
        let store = store.clone();
        let saved = saved.clone();
        if slint::spawn_local(async move {
            let outcome = if let Some((host, expected)) = remove {
                store
                    .set_trusted_host_key(Shell::request(owner), &host, Some(expected), None)
                    .await
            } else {
                Ok(())
            };
            let result = store.trusted_hosts(Shell::request(owner)).await;
            let Some(window) = weak.upgrade() else { return };
            match result {
                Ok(keys) => {
                    window.set_trust_rows(model(keys.iter().map(row)));
                    *saved.borrow_mut() = keys;
                    window.set_trust_error(match outcome {
                        Ok(()) => 0,
                        Err(Error::Conflict) => 1,
                        Err(_) => 2,
                    });
                }
                Err(_) => window.set_trust_error(2),
            }
            window.set_trust_busy(false);
        })
        .is_err()
        {
            window.set_trust_busy(false);
            window.set_trust_error(2);
        }
    });
}
