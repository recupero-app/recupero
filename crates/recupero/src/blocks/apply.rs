//! Sends the writes to the target calendar, each one conditional.

use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use recupero_caldav::{Client, Condition, block_ics};

use super::{Content, Ledger, LedgerBlock, Op, block_event, block_hash, block_uid};
use crate::health::Heartbeat;
use crate::units::{UnitKey, leg_name};

/// What [`apply`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Applied {
    pub created: u32,
    pub updated: u32,
    pub deleted: u32,
    /// Tasks whose block was changed on the server meanwhile (HTTP 412).
    pub conflicts: Vec<String>,
    /// The first other error.
    pub error: Option<String>,
    /// Writes not sent, as the server cannot be reached or the worker is to
    /// stop; the next plan makes up for them.
    pub postponed: usize,
    /// Whether a write did not arrive, as the server could not be reached.
    pub unreachable: bool,
}

impl Applied {
    #[must_use]
    pub fn wrote(&self) -> bool {
        self.created + self.updated + self.deleted > 0
    }
}

/// Counts `ops` without writing (dry run).
#[must_use]
pub fn count(ops: &[Op]) -> Applied {
    let mut out = Applied::default();
    for op in ops {
        match op {
            Op::Create { .. } => out.created += 1,
            Op::Update { .. } => out.updated += 1,
            Op::Delete { .. } => out.deleted += 1,
        }
    }
    out
}

/// Sends `ops` and records the results in the ledger. Every write is
/// conditional: a new block only where nothing is (`If-None-Match: *`),
/// a change or deletion only of the version last seen (`If-Match`). A
/// refused write (412) leaves the block as it is on the server and in the
/// ledger; the next read sees the change and the block becomes fixed. A
/// block that has started and cannot be deleted is given up: Recupero no
/// longer reads it, so it would never learn its new version.
/// `content` holds each open unit's title and description.
///
/// After every write `save` gets the ledger as it then is, so that it tells
/// what is on the server even if the worker is killed. If the server cannot
/// be reached (not: if it refuses one block), or the worker is to stop, the
/// other writes are left out.
pub fn apply(
    client: &Client<'_>,
    ledger: &mut Ledger,
    ops: &[Op],
    content: &BTreeMap<UnitKey, Content>,
    now: Timestamp,
    heartbeat: &Heartbeat,
    save: impl Fn(&Ledger),
) -> Applied {
    let mut out = Applied::default();
    let mut removed = BTreeSet::new();
    for (sent, op) in ops.iter().enumerate() {
        if heartbeat.stopping() {
            out.postponed = ops.len() - sent;
            break;
        }
        heartbeat.beat();
        let (task, result) = match op {
            Op::Create { key, start, end } => (
                key.task.clone(),
                create(client, ledger, key, (*start, *end), content.get(key), now),
            ),
            Op::Update { index, start, end } => {
                let key = ledger.blocks[*index].key();
                let result = update(
                    client,
                    ledger,
                    *index,
                    (*start, *end),
                    content.get(&key),
                    now,
                );
                (key.task, result)
            }
            Op::Delete { index } => {
                let block = &ledger.blocks[*index];
                let result = match &block.etag {
                    Some(etag) => client.delete(&block.href, etag),
                    None => Err(refused("DELETE", &block.href)),
                };
                if result.is_ok() {
                    removed.insert(*index);
                } else if block.start < now
                    && result
                        .as_ref()
                        .is_err_and(recupero_caldav::Error::is_precondition_failed)
                {
                    removed.insert(*index);
                    continue;
                }
                (block.task.clone(), result)
            }
        };
        match result {
            Ok(()) => {
                match op {
                    Op::Create { .. } => out.created += 1,
                    Op::Update { .. } => out.updated += 1,
                    Op::Delete { .. } => out.deleted += 1,
                }
                // The indexes in `ops` hold until all is sent.
                let mut current = ledger.clone();
                current.drop_blocks(&removed);
                save(&current);
            }
            Err(error) if error.is_precondition_failed() => out.conflicts.push(task),
            Err(error) => {
                out.unreachable = error.is_transport();
                out.error.get_or_insert_with(|| error.to_string());
                if out.unreachable {
                    out.postponed = ops.len() - sent - 1;
                    break;
                }
            }
        }
    }
    ledger.drop_blocks(&removed);
    out.conflicts.sort();
    out.conflicts.dedup();
    out
}

/// A write refused before it was sent: the block's `ETag` is unknown, so
/// it cannot be changed safely.
fn refused(method: &str, href: &str) -> recupero_caldav::Error {
    recupero_caldav::Error::Status {
        method: method.to_owned(),
        path: href.to_owned(),
        status: 412,
    }
}

/// Writes a new block and records it.
fn create(
    client: &Client<'_>,
    ledger: &mut Ledger,
    key: &UnitKey,
    span: (Timestamp, Timestamp),
    content: Option<&Content>,
    now: Timestamp,
) -> Result<(), recupero_caldav::Error> {
    let number = ledger.next_number;
    ledger.next_number += 1;
    let uid = block_uid(&key.task, number);
    let collection = ledger.collection.trim_end_matches('/');
    let href = format!("{collection}/{uid}.ics");
    let mut event = block_event(&uid, key, span, content, 0, now);
    let hash = block_hash(&event.hash_input());
    event.hash = &hash;
    let etag = write(client, &href, &block_ics(&event), Condition::Absent)?;
    ledger.blocks.push(LedgerBlock {
        href,
        etag,
        task: key.task.clone(),
        item: key.item.clone(),
        start: span.0,
        end: span.1,
        fixed: false,
        sequence: 0,
        hash,
        written: Some(span.1.duration_since(span.0)),
        travel: key.travel.map(|l| leg_name(l).to_owned()),
        source: None,
        run: None,
        uid,
    });
    Ok(())
}

/// Moves a block or writes its new content, only if it is still the
/// version last seen.
fn update(
    client: &Client<'_>,
    ledger: &mut Ledger,
    index: usize,
    span: (Timestamp, Timestamp),
    content: Option<&Content>,
    now: Timestamp,
) -> Result<(), recupero_caldav::Error> {
    let block = &ledger.blocks[index];
    let Some(etag) = &block.etag else {
        return Err(refused("PUT", &block.href));
    };
    let key = block.key();
    let sequence = block.sequence + 1;
    let mut event = block_event(&block.uid, &key, span, content, sequence, now);
    let hash = block_hash(&event.hash_input());
    event.hash = &hash;
    let etag = write(
        client,
        &block.href,
        &block_ics(&event),
        Condition::Matches(etag),
    )?;
    let block = &mut ledger.blocks[index];
    block.etag = etag;
    block.start = span.0;
    block.end = span.1;
    block.sequence = sequence;
    block.hash = hash;
    block.written = Some(span.1.duration_since(span.0));
    Ok(())
}

/// Writes one object and returns its `ETag`, asking for it if the server
/// did not send one with the answer.
fn write(
    client: &Client<'_>,
    href: &str,
    ics: &str,
    condition: Condition<'_>,
) -> Result<Option<String>, recupero_caldav::Error> {
    match client.put(href, ics, condition)? {
        Some(etag) => Ok(Some(etag)),
        None => client.etag(href),
    }
}
