use std::fmt;
use std::sync::Arc;

use ::redis::aio::{ConnectionLike, MultiplexedConnection};
use ::redis::{Cmd, Pipeline, RedisFuture, Value};

use super::prefix;

/// A connection of its own, which [`Connection::dedicated`](super::Connection::dedicated) opens for blocking
/// commands and for `WATCH`.
///
/// It runs every command a [`Connection`](super::Connection) does, through the same
/// [`Commands`](super::Commands), [pipelines](super::client::Pipeline), and [scripts](super::client::Script), and
/// adds the same [prefix](super::Connection::prefix) to their keys. Clones share the connection, which closes when
/// the last one is dropped.
#[derive(Clone)]
pub struct DedicatedConnection {
    connection: MultiplexedConnection,
    prefix: Arc<str>,
}

impl DedicatedConnection {
    pub(super) const fn new(connection: MultiplexedConnection, prefix: Arc<str>) -> Self {
        Self { connection, prefix }
    }
}

impl fmt::Debug for DedicatedConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DedicatedConnection").finish_non_exhaustive()
    }
}

impl ConnectionLike for DedicatedConnection {
    fn req_packed_command<'a>(&'a mut self, cmd: &'a Cmd) -> RedisFuture<'a, Value> {
        let sent = prefix::command(&self.prefix, cmd);

        Box::pin(async move { self.connection.req_packed_command(&sent).await })
    }

    fn req_packed_commands<'a>(
        &'a mut self,
        pipeline: &'a Pipeline,
        offset: usize,
        count: usize,
    ) -> RedisFuture<'a, Vec<Value>> {
        let sent = prefix::pipeline(&self.prefix, pipeline);

        Box::pin(async move { self.connection.req_packed_commands(&sent, offset, count).await })
    }

    fn get_db(&self) -> i64 {
        self.connection.get_db()
    }
}
