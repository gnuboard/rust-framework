//! The prefix that `config.redis.prefix` adds to every key and channel, as the `phpredis` client
//! adds PHP Laravel's `redis.options.prefix`.
//!
//! Every command passes through here on its way to the server, so the cache, queues, sessions, and
//! the application's own commands all keep their keys under the prefix. Replies come back as Redis
//! sends them, so the keys that `KEYS`, `SCAN`, and `BLPOP` return still have the prefix.

use std::borrow::Cow;
use std::ops::Range;

use ::redis::{Arg, Cmd, Pipeline};

/// `name` with the prefix in front of it.
pub(super) fn name(prefix: &str, name: &[u8]) -> Vec<u8> {
    [prefix.as_bytes(), name].concat()
}

/// The command with the prefix in front of each of its keys.
pub(super) fn command<'a>(prefix: &str, cmd: &'a Cmd) -> Cow<'a, Cmd> {
    if prefix.is_empty() {
        return Cow::Borrowed(cmd);
    }
    let cursor = cursor(cmd);
    let args: Vec<&[u8]> = cmd
        .args_iter()
        .map(|arg| match arg {
            Arg::Simple(arg) => arg,
            _ => cursor.as_deref().unwrap_or_default(),
        })
        .collect();
    let keys = keys(&args);
    if keys.is_empty() {
        return Cow::Borrowed(cmd);
    }

    let mut prefixed = Cmd::with_capacity(args.len(), args.iter().map(|arg| arg.len()).sum());
    for (index, arg) in args.iter().enumerate() {
        if keys.contains(&index) {
            prefixed.arg(name(prefix, arg));
        } else {
            prefixed.arg(*arg);
        }
    }
    prefixed.set_no_response(cmd.is_no_response());

    Cow::Owned(prefixed)
}

/// The pipeline with the prefix in front of each key of its commands.
pub(super) fn pipeline<'a>(prefix: &str, pipeline: &'a Pipeline) -> Cow<'a, Pipeline> {
    if prefix.is_empty() {
        return Cow::Borrowed(pipeline);
    }

    let mut prefixed = ::redis::pipe();
    if pipeline.is_transaction() {
        prefixed.atomic();
    }
    for cmd in pipeline.cmd_iter() {
        prefixed.add_command(command(prefix, cmd).into_owned());
    }

    Cow::Owned(prefixed)
}

/// The cursor of a command that iterates, such as `SSCAN`. [`Cmd`] shows where the cursor goes but
/// not its value, which only the packed command has.
fn cursor(cmd: &Cmd) -> Option<Vec<u8>> {
    let index = cmd.args_iter().position(|arg| !matches!(arg, Arg::Simple(_)))?;
    let packed = cmd.get_packed_command();

    let mut rest = after_line(&packed)?;
    for _ in 0..index {
        let (_, next) = bulk_string(rest)?;
        rest = next;
    }

    bulk_string(rest).map(|(cursor, _)| cursor.to_vec())
}

/// Splits a RESP bulk string, such as `$3\r\nGET\r\n`, from the bytes after it.
fn bulk_string(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let body = after_line(bytes)?;
    let length = number(&bytes[1..bytes.len() - body.len() - 2])?;

    Some((body.get(..length)?, body.get(length + 2..)?))
}

fn after_line(bytes: &[u8]) -> Option<&[u8]> {
    let end = bytes.windows(2).position(|pair| pair == b"\r\n")?;

    bytes.get(end + 2..)
}

fn number(arg: &[u8]) -> Option<usize> {
    std::str::from_utf8(arg).ok()?.parse().ok()
}

/// The positions of a command's keys and channels, where its name is at position 0. The choices
/// are those of `phpredis`, so an application shares its keys with a PHP Laravel application:
///
/// - The pattern of `KEYS` gets the prefix, and the pattern of `SCAN` doesn't.
/// - `SORT` adds the prefix to the key it sorts, but not to its `BY`, `GET`, and `STORE` keys.
/// - A script's keys get the prefix, and its other arguments don't.
/// - A command this doesn't know, such as a module's, is sent as it is.
fn keys(args: &[&[u8]]) -> Vec<usize> {
    let Some(name) = args.first() else {
        return Vec::new();
    };
    let end = args.len();
    let first = |count: usize| -> Vec<usize> { (1..end.min(count + 1)).collect() };

    match String::from_utf8_lossy(name).to_ascii_uppercase().as_str() {
        "APPEND"
        | "BITCOUNT"
        | "BITFIELD"
        | "BITFIELD_RO"
        | "BITPOS"
        | "DECR"
        | "DECRBY"
        | "DELEX"
        | "DELIFEQ"
        | "DIGEST"
        | "DUMP"
        | "EXPIRE"
        | "EXPIREAT"
        | "EXPIRETIME"
        | "GEOADD"
        | "GEODIST"
        | "GEOHASH"
        | "GEOPOS"
        | "GEORADIUSBYMEMBER_RO"
        | "GEORADIUS_RO"
        | "GEOSEARCH"
        | "GET"
        | "GETBIT"
        | "GETDEL"
        | "GETEX"
        | "GETRANGE"
        | "GETSET"
        | "HDEL"
        | "HEXISTS"
        | "HEXPIRE"
        | "HEXPIREAT"
        | "HEXPIRETIME"
        | "HGET"
        | "HGETALL"
        | "HGETDEL"
        | "HGETEX"
        | "HINCRBY"
        | "HINCRBYFLOAT"
        | "HKEYS"
        | "HLEN"
        | "HMGET"
        | "HMSET"
        | "HPERSIST"
        | "HPEXPIRE"
        | "HPEXPIREAT"
        | "HPEXPIRETIME"
        | "HPTTL"
        | "HRANDFIELD"
        | "HSCAN"
        | "HSET"
        | "HSETEX"
        | "HSETNX"
        | "HSTRLEN"
        | "HTTL"
        | "HVALS"
        | "INCR"
        | "INCRBY"
        | "INCRBYFLOAT"
        | "KEYS"
        | "LINDEX"
        | "LINSERT"
        | "LLEN"
        | "LPOP"
        | "LPOS"
        | "LPUSH"
        | "LPUSHX"
        | "LRANGE"
        | "LREM"
        | "LSET"
        | "LTRIM"
        | "MOVE"
        | "PERSIST"
        | "PEXPIRE"
        | "PEXPIREAT"
        | "PEXPIRETIME"
        | "PFADD"
        | "PSETEX"
        | "PTTL"
        | "PUBLISH"
        | "RESTORE"
        | "RPOP"
        | "RPUSH"
        | "RPUSHX"
        | "SADD"
        | "SCARD"
        | "SET"
        | "SETBIT"
        | "SETEX"
        | "SETNX"
        | "SETRANGE"
        | "SISMEMBER"
        | "SMEMBERS"
        | "SMISMEMBER"
        | "SORT"
        | "SORT_RO"
        | "SPOP"
        | "SPUBLISH"
        | "SRANDMEMBER"
        | "SREM"
        | "SSCAN"
        | "STRLEN"
        | "SUBSTR"
        | "TTL"
        | "TYPE"
        | "VADD"
        | "VCARD"
        | "VDIM"
        | "VEMB"
        | "VGETATTR"
        | "VINFO"
        | "VISMEMBER"
        | "VLINKS"
        | "VRANDMEMBER"
        | "VRANGE"
        | "VREM"
        | "VSETATTR"
        | "VSIM"
        | "XACK"
        | "XACKDEL"
        | "XADD"
        | "XAUTOCLAIM"
        | "XCLAIM"
        | "XDEL"
        | "XDELEX"
        | "XLEN"
        | "XPENDING"
        | "XRANGE"
        | "XREVRANGE"
        | "XSETID"
        | "XTRIM"
        | "ZADD"
        | "ZCARD"
        | "ZCOUNT"
        | "ZINCRBY"
        | "ZLEXCOUNT"
        | "ZMSCORE"
        | "ZPOPMAX"
        | "ZPOPMIN"
        | "ZRANDMEMBER"
        | "ZRANGE"
        | "ZRANGEBYLEX"
        | "ZRANGEBYSCORE"
        | "ZRANK"
        | "ZREM"
        | "ZREMRANGEBYLEX"
        | "ZREMRANGEBYRANK"
        | "ZREMRANGEBYSCORE"
        | "ZREVRANGE"
        | "ZREVRANGEBYLEX"
        | "ZREVRANGEBYSCORE"
        | "ZREVRANK"
        | "ZSCAN"
        | "ZSCORE" => first(1),
        "BLMOVE" | "BRPOPLPUSH" | "COPY" | "GEOSEARCHSTORE" | "LCS" | "LMOVE" | "RENAME" | "RENAMENX" | "RPOPLPUSH"
        | "SMOVE" | "ZRANGESTORE" => first(2),
        "DEL" | "EXISTS" | "MGET" | "PFCOUNT" | "PFMERGE" | "PSUBSCRIBE" | "PUNSUBSCRIBE" | "SDIFF" | "SDIFFSTORE"
        | "SINTER" | "SINTERSTORE" | "SSUBSCRIBE" | "SUBSCRIBE" | "SUNION" | "SUNIONSTORE" | "SUNSUBSCRIBE"
        | "TOUCH" | "UNLINK" | "UNSUBSCRIBE" | "WATCH" => (1..end).collect(),
        // The last argument is the timeout...
        "BLPOP" | "BRPOP" | "BZPOPMAX" | "BZPOPMIN" => (1..end.saturating_sub(1)).collect(),
        "MSET" | "MSETNX" => (1..end).step_by(2).collect(),
        // A value follows each of the keys...
        "MSETEX" => {
            let keys = args.get(1).and_then(|arg| number(arg)).unwrap_or(0);
            (2..end).step_by(2).take(keys).collect()
        }
        "BITOP" => (2..end).collect(),
        "OBJECT" | "XGROUP" | "XINFO" => (2..end.min(3)).collect(),
        "MEMORY" if is(args, 1, "USAGE") => (2..end.min(3)).collect(),
        "PUBSUB" if is(args, 1, "NUMSUB") || is(args, 1, "SHARDNUMSUB") => (2..end).collect(),
        "EVAL" | "EVALSHA" | "EVALSHA_RO" | "EVAL_RO" | "FCALL" | "FCALL_RO" | "BLMPOP" | "BZMPOP" => {
            counted(args, 2).collect()
        }
        "LMPOP" | "SINTERCARD" | "ZDIFF" | "ZINTER" | "ZINTERCARD" | "ZMPOP" | "ZUNION" => counted(args, 1).collect(),
        "ZDIFFSTORE" | "ZINTERSTORE" | "ZUNIONSTORE" => {
            std::iter::once(1).filter(|_| end > 1).chain(counted(args, 2)).collect()
        }
        "GEORADIUS" => stored_geo_search(args, 6),
        "GEORADIUSBYMEMBER" => stored_geo_search(args, 5),
        "MIGRATE" => migrated(args),
        // A group or consumer may be called `streams` too, so skip `GROUP`, the group, and the consumer...
        "XREADGROUP" => streams(args, 4),
        "XREAD" => streams(args, 1),
        _ => Vec::new(),
    }
}

fn is(args: &[&[u8]], index: usize, word: &str) -> bool {
    args.get(index)
        .is_some_and(|arg| arg.eq_ignore_ascii_case(word.as_bytes()))
}

/// The keys that follow their count, which is at `count`.
fn counted(args: &[&[u8]], count: usize) -> Range<usize> {
    let keys = args.get(count).and_then(|arg| number(arg)).unwrap_or(0);
    let start = count + 1;

    start..start.saturating_add(keys).min(args.len()).max(start)
}

/// The key of a geo search, and the key its `STORE` or `STOREDIST` option names. Its options start
/// at `options`.
fn stored_geo_search(args: &[&[u8]], options: usize) -> Vec<usize> {
    let mut keys: Vec<usize> = (1..args.len().min(2)).collect();
    keys.extend(
        (options..args.len())
            .filter(|&index| is(args, index, "STORE") || is(args, index, "STOREDIST"))
            .map(|index| index + 1)
            .filter(|&index| index < args.len()),
    );

    keys
}

/// The one key of `MIGRATE`, or the keys after its `KEYS` option when the one key is empty.
fn migrated(args: &[&[u8]]) -> Vec<usize> {
    match args.get(3) {
        None => Vec::new(),
        Some(key) if !key.is_empty() => vec![3],
        Some(_) => (6..args.len())
            .find(|&index| is(args, index, "KEYS"))
            .map(|index| (index + 1..args.len()).collect())
            .unwrap_or_default(),
    }
}

/// The streams after `STREAMS`, which as many IDs follow. The word is looked for from `start`.
fn streams(args: &[&[u8]], start: usize) -> Vec<usize> {
    (start..args.len())
        .find(|&index| is(args, index, "STREAMS"))
        .map(|index| {
            let first = index + 1;
            (first..first + (args.len() - first) / 2).collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sent(cmd: &Cmd) -> String {
        let packed = command("p:", cmd).get_packed_command();
        let mut rest = after_line(&packed).unwrap();
        let mut args = Vec::new();
        while !rest.is_empty() {
            let (arg, next) = bulk_string(rest).unwrap();
            args.push(String::from_utf8(arg.to_vec()).unwrap());
            rest = next;
        }

        args.join(" ")
    }

    fn words(line: &str) -> Cmd {
        let mut cmd = Cmd::new();
        for word in line.split(' ') {
            cmd.arg(if word == "''" { "" } else { word });
        }

        cmd
    }

    // What phpredis 6.3 sends for the same calls with `OPT_PREFIX` set to `p:`...
    #[test]
    fn keys_get_the_prefix_where_phpredis_adds_it() {
        for (given, expected) in [
            ("KEYS *", "KEYS p:*"),
            ("SCAN 0 COUNT 10 MATCH m*", "SCAN 0 COUNT 10 MATCH m*"),
            ("SSCAN s 0 MATCH m*", "SSCAN p:s 0 MATCH m*"),
            (
                "SORT l BY w_* STORE dst GET o_* GET #",
                "SORT p:l BY w_* STORE dst GET o_* GET #",
            ),
            ("PUBLISH ch k", "PUBLISH p:ch k"),
            ("EVAL s 2 a b c", "EVAL s 2 p:a p:b c"),
            ("EVALSHA s 1 a b c", "EVALSHA s 1 p:a b c"),
            ("OBJECT encoding o", "OBJECT encoding p:o"),
            ("BITOP AND d a b", "BITOP AND p:d p:a p:b"),
            ("XREAD STREAMS s1 s2 0 0", "XREAD STREAMS p:s1 p:s2 0 0"),
            (
                "XREADGROUP GROUP g c STREAMS s1 >",
                "XREADGROUP GROUP g c STREAMS p:s1 >",
            ),
            ("XINFO STREAM s1", "XINFO STREAM p:s1"),
            ("XGROUP CREATE s1 g 0", "XGROUP CREATE p:s1 g 0"),
            ("MIGRATE h 1 k1 0 10", "MIGRATE h 1 p:k1 0 10"),
            ("MIGRATE h 1 '' 0 10 KEYS k1 k2", "MIGRATE h 1  0 10 KEYS p:k1 p:k2"),
            ("RENAME a b", "RENAME p:a p:b"),
            ("MSET a 1 b 2", "MSET p:a 1 p:b 2"),
            ("ZUNIONSTORE d 2 a b", "ZUNIONSTORE p:d 2 p:a p:b"),
            ("GEORADIUS g 1 2 3 m STORE d", "GEORADIUS p:g 1 2 3 m STORE p:d"),
            ("BLPOP a b 1", "BLPOP p:a p:b 1"),
            ("BRPOPLPUSH a b 1", "BRPOPLPUSH p:a p:b 1"),
            ("RANDOMKEY", "RANDOMKEY"),
            ("PUBSUB channels c*", "PUBSUB channels c*"),
            ("PUBSUB numsub c1", "PUBSUB numsub p:c1"),
            ("WATCH w", "WATCH p:w"),
            ("SINTERCARD 2 a b", "SINTERCARD 2 p:a p:b"),
            ("LMPOP 2 a b LEFT", "LMPOP 2 p:a p:b LEFT"),
            ("COPY a b", "COPY p:a p:b"),
            ("PFMERGE d a b", "PFMERGE p:d p:a p:b"),
            ("LCS a b", "LCS p:a p:b"),
            ("FCALL f 1 a b", "FCALL f 1 p:a b"),
            (
                "GEOSEARCHSTORE d s FROMMEMBER m BYBOX 10 10 km",
                "GEOSEARCHSTORE p:d p:s FROMMEMBER m BYBOX 10 10 km",
            ),
            ("SUBSCRIBE ch1", "SUBSCRIBE p:ch1"),
            ("PSUBSCRIBE ch1", "PSUBSCRIBE p:ch1"),
            ("DELIFEQ k v", "DELIFEQ p:k v"),
            ("VADD v VALUES 2 1 2 m", "VADD p:v VALUES 2 1 2 m"),
            ("VSIM v ELE m", "VSIM p:v ELE m"),
            ("VRANGE v - + 5", "VRANGE p:v - + 5"),
        ] {
            assert_eq!(sent(&words(given)), expected);
        }
    }

    #[test]
    fn values_options_and_unknown_commands_stay_as_they_are() {
        for (given, expected) in [
            ("set name Taylor EX 60", "set p:name Taylor EX 60"),
            ("MGET a b", "MGET p:a p:b"),
            ("PING", "PING"),
            ("FLUSHDB", "FLUSHDB"),
            ("CLIENT ID", "CLIENT ID"),
            ("MEMORY USAGE a SAMPLES 5", "MEMORY USAGE p:a SAMPLES 5"),
            ("MEMORY DOCTOR", "MEMORY DOCTOR"),
            (
                "XREAD COUNT 2 BLOCK 5 streams s1 $",
                "XREAD COUNT 2 BLOCK 5 streams p:s1 $",
            ),
            // A group called `streams` isn't the option...
            (
                "XREADGROUP GROUP streams c COUNT 1 STREAMS s1 >",
                "XREADGROUP GROUP streams c COUNT 1 STREAMS p:s1 >",
            ),
            // A member called `store` isn't the option either...
            (
                "GEORADIUSBYMEMBER g store 5 km STOREDIST d",
                "GEORADIUSBYMEMBER p:g store 5 km STOREDIST p:d",
            ),
            // phpredis 6.3 has no method for these...
            ("DELEX k IFEQ v", "DELEX p:k IFEQ v"),
            ("DIGEST k", "DIGEST p:k"),
            ("MSETEX 2 a 1 b 2 NX EX 60", "MSETEX 2 p:a 1 p:b 2 NX EX 60"),
            ("JSON.GET doc $", "JSON.GET doc $"),
        ] {
            assert_eq!(sent(&words(given)), expected);
        }
    }

    #[test]
    fn incomplete_commands_are_left_for_the_server_to_refuse() {
        for (given, expected) in [
            ("GET", "GET"),
            ("BLPOP", "BLPOP"),
            ("EVAL s", "EVAL s"),
            ("EVAL s many a", "EVAL s many a"),
            ("EVAL s 18446744073709551615 a", "EVAL s 18446744073709551615 p:a"),
            ("LMPOP", "LMPOP"),
            ("ZUNIONSTORE", "ZUNIONSTORE"),
            ("ZUNIONSTORE d", "ZUNIONSTORE p:d"),
            ("XREAD STREAMS", "XREAD STREAMS"),
            ("MIGRATE h 1", "MIGRATE h 1"),
            ("MSETEX", "MSETEX"),
            ("MSETEX 3 a 1", "MSETEX 3 p:a 1"),
            ("GEORADIUS g 1 2 3 m STORE", "GEORADIUS p:g 1 2 3 m STORE"),
        ] {
            assert_eq!(sent(&words(given)), expected);
        }
        assert!(matches!(command("p:", &Cmd::new()), Cow::Borrowed(_)));
    }

    #[test]
    fn iterators_keep_their_cursor() {
        let mut scan = ::redis::cmd("SSCAN");
        scan.arg("tags").cursor_arg(17).arg("MATCH").arg("m*");

        assert_eq!(sent(&scan), "SSCAN p:tags 17 MATCH m*");
    }

    #[test]
    fn no_prefix_sends_the_command_itself() {
        let cmd = words("GET name");
        let mut transaction = ::redis::pipe();
        transaction.atomic().set("name", "Taylor");

        assert!(matches!(command("", &cmd), Cow::Borrowed(_)));
        assert!(matches!(pipeline("", &transaction), Cow::Borrowed(_)));
    }

    #[test]
    fn pipelines_keep_their_transaction() {
        for atomic in [true, false] {
            let mut given = ::redis::pipe();
            let mut expected = ::redis::pipe();
            if atomic {
                given.atomic();
                expected.atomic();
            }
            given.set("name", "Taylor").ignore().incr("visits", 1);
            expected.set("p:name", "Taylor").ignore().incr("p:visits", 1);

            assert_eq!(
                pipeline("p:", &given).get_packed_pipeline(),
                expected.get_packed_pipeline()
            );
        }
    }
}
