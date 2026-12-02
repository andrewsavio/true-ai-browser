//! A bounded connection pool with exclusive leases and per-route reuse.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

use tokio::sync::Notify;
use tokio::time::timeout;

use crate::http2::Connection;
use crate::{BrowserError, PoolConfig, Result};

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct Route {
    pub(crate) origin: String,
    pub(crate) proxy: Option<usize>,
}

struct IdleConnection {
    route: Route,
    connection: Connection,
    idle_since: Instant,
}

#[derive(Default)]
struct State {
    active: HashMap<String, usize>,
    total_active: usize,
    idle: Vec<IdleConnection>,
}

pub(crate) struct ConnectionPool {
    state: Mutex<State>,
    changed: Notify,
    config: PoolConfig,
}

impl ConnectionPool {
    pub(crate) fn new(config: PoolConfig) -> Self {
        Self {
            state: Mutex::default(),
            changed: Notify::new(),
            config,
        }
    }

    pub(crate) async fn acquire(&self, route: Route) -> Result<Lease<'_>> {
        timeout(self.config.acquire_timeout, async {
            loop {
                let changed = self.changed.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                if let Some(lease) = self.try_acquire(&route) {
                    return lease;
                }
                changed.await;
            }
        })
        .await
        .map_err(|_| BrowserError::PoolExhausted("connection acquisition timed out".into()))
    }

    fn try_acquire(&self, route: &Route) -> Option<Lease<'_>> {
        let mut state = self.state.lock().expect("connection pool poisoned");
        state.idle.retain(|idle| {
            idle.idle_since.elapsed() < self.config.idle_timeout
                && idle.connection.created_at.elapsed() < self.config.max_connection_age
                && idle.connection.is_open()
        });
        let active_for_origin = state.active.get(&route.origin).copied().unwrap_or(0);
        if active_for_origin >= self.config.max_connections_per_origin
            || state.total_active >= self.config.max_total_connections
        {
            return None;
        }
        let connection = if let Some(index) =
            state.idle.iter().rposition(|idle| idle.route == *route)
        {
            Some(state.idle.remove(index).connection)
        } else {
            let mut idle_for_origin =
                state.idle.iter().enumerate().filter_map(|(index, idle)| {
                    (idle.route.origin == route.origin).then_some(index)
                });
            let first = idle_for_origin.next();
            if let Some(index) = first
                && active_for_origin + 1 + idle_for_origin.count()
                    >= self.config.max_connections_per_origin
            {
                state.idle.remove(index);
            } else if state.total_active + state.idle.len() >= self.config.max_total_connections {
                state.idle.remove(0);
            }
            None
        };
        *state.active.entry(route.origin.clone()).or_default() += 1;
        state.total_active += 1;
        Some(Lease {
            pool: self,
            route: route.clone(),
            connection,
            reusable: false,
        })
    }
}

pub(crate) struct Lease<'a> {
    pool: &'a ConnectionPool,
    route: Route,
    pub(crate) connection: Option<Connection>,
    pub(crate) reusable: bool,
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        let mut state = self.pool.state.lock().expect("connection pool poisoned");
        let active = state
            .active
            .get_mut(&self.route.origin)
            .expect("active origin lease");
        *active -= 1;
        if *active == 0 {
            state.active.remove(&self.route.origin);
        }
        state.total_active -= 1;
        if let Some(connection) = self.connection.take()
            && self.reusable
            && connection.is_open()
            && connection.created_at.elapsed() < self.pool.config.max_connection_age
        {
            state.idle.push(IdleConnection {
                route: self.route.clone(),
                connection,
                idle_since: Instant::now(),
            });
        }
        drop(state);
        self.pool.changed.notify_waiters();
    }
}
