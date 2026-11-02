//! Request generations and stale-response admission shared by UI application controllers.

use leptos::prelude::{GetValue, LocalStorage, SetValue, StoredValue};

/// Copyable handle to the request epochs owned by one browser session.
///
/// Callers can snapshot or advance a named epoch, but cannot write arbitrary generations. This
/// keeps reconnect and latest-request admission monotonic across views and feature controllers.
#[derive(Clone, Copy)]
pub(in crate::app) struct SessionRequestAuthority {
    connection: StoredValue<u64, LocalStorage>,
    auth: StoredValue<u64, LocalStorage>,
    catalog: StoredValue<u64, LocalStorage>,
}

impl SessionRequestAuthority {
    pub(in crate::app) fn new() -> Self {
        Self {
            connection: StoredValue::new_local(0),
            auth: StoredValue::new_local(0),
            catalog: StoredValue::new_local(0),
        }
    }

    pub(in crate::app) fn connection_generation(self) -> u64 {
        self.connection.get_value()
    }

    pub(in crate::app) fn begin_connection(self) -> u64 {
        let generation = self.connection_generation().wrapping_add(1).max(1);
        self.connection.set_value(generation);
        generation
    }

    pub(in crate::app) fn accepts_connection(self, generation: u64) -> bool {
        self.connection_generation() == generation
    }

    pub(in crate::app) fn begin_auth(self) -> (u64, u64) {
        let connection = self.connection_generation();
        let request = self.auth.get_value().wrapping_add(1).max(1);
        self.auth.set_value(request);
        (connection, request)
    }

    pub(in crate::app) fn accepts_auth(self, connection: u64, request: u64) -> bool {
        self.accepts_connection(connection) && self.auth.get_value() == request
    }

    pub(in crate::app) fn begin_catalog(self) -> u64 {
        let generation = self.catalog.get_value().wrapping_add(1).max(1);
        self.catalog.set_value(generation);
        generation
    }

    pub(in crate::app) fn accepts_catalog(self, generation: u64) -> bool {
        self.catalog.get_value() == generation
    }
}
