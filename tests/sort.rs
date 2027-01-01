// SPDX-License-Identifier: AGPL-3.0-only
#[path = "common/client.rs"]
#[allow(dead_code)]
mod client;
#[allow(dead_code)]
mod common;

use client::{array, integer, ok, queued, Client, Reply};
use common::Server;
use std::time::{Duration, Instant};

/// Send a command written as one line; no argument may contain a space.
fn run(client: &mut Client, line: &str) -> Reply {
    let args: Vec<&[u8]> = line.split(' ').map(str::as_bytes).collect();
    client.call(&args)
}

fn bulk(value: impl AsRef<[u8]>) -> Reply {
    Reply::Bulk(Some(value.as_ref().to_vec()))
}

fn values<T: AsRef<[u8]>>(items: &[T]) -> Reply {
    array(items.iter().map(bulk).collect())
}

fn error(message: &str) -> Reply {
    Reply::Error(message.as_bytes().to_vec())
}

fn not_a_number() -> Reply {
    error("ERR One or more scores can't be converted into double")
}

fn wrong_type() -> Reply {
    error("WRONGTYPE Operation against a key holding the wrong kind of value")
}

fn not_an_integer() -> Reply {
    error("ERR value is not an integer or out of range")
}

#[test]
fn numbers_sort_in_lists_sets_and_sorted_sets() {
    let server = Server::start();
    let mut c = Client::new(&server);
    assert_eq!(run(&mut c, "RPUSH list 10 9 -1.5 1e3"), integer(4));
    assert_eq!(run(&mut c, "SADD set 10 9 -1.5 1e3"), integer(4));
    // The scores run against the members, which are what gets sorted.
    assert_eq!(run(&mut c, "ZADD zset 1 1e3 2 10 3 9 4 -1.5"), integer(4));
    for command in ["SORT", "SORT_RO", "sort"] {
        for key in ["list", "set", "zset"] {
            let ascending = values(&["-1.5", "9", "10", "1e3"]);
            assert_eq!(run(&mut c, &format!("{command} {key}")), ascending);
            assert_eq!(run(&mut c, &format!("{command} {key} asc")), ascending);
            assert_eq!(
                run(&mut c, &format!("{command} {key} DESC")),
                values(&["1e3", "10", "9", "-1.5"])
            );
        }
        assert_eq!(run(&mut c, &format!("{command} missing")), array(vec![]));
    }
    assert_eq!(
        run(&mut c, "LRANGE list 0 -1"),
        values(&["10", "9", "-1.5", "1e3"])
    );
}

#[test]
fn equal_numbers_are_ordered_by_their_bytes() {
    let server = Server::start();
    let mut c = Client::new(&server);
    let ascending = ["+1", "001", "01", "0x1", "1", "1.", "1.0", "10e-1", "1e0"];
    let descending: Vec<_> = ascending.iter().rev().collect();
    assert_eq!(
        run(&mut c, "RPUSH list 1 1.0 01 +1 1e0 0x1 1. 10e-1 001"),
        integer(9)
    );
    assert_eq!(
        run(&mut c, "SADD set 001 10e-1 1. 0x1 1e0 +1 01 1.0 1"),
        integer(9)
    );
    for key in ["list", "set"] {
        assert_eq!(run(&mut c, &format!("SORT {key}")), values(&ascending));
        assert_eq!(
            run(&mut c, &format!("SORT {key} DESC")),
            values(&descending)
        );
        assert_eq!(
            run(&mut c, &format!("SORT {key} LIMIT 3 2")),
            values(&ascending[3..5])
        );
    }
    assert_eq!(run(&mut c, "RPUSH zeros 0 -0 0.0 +0 -0.0"), integer(5));
    assert_eq!(
        run(&mut c, "SORT zeros"),
        values(&["+0", "-0", "-0.0", "0", "0.0"])
    );
}

#[test]
fn numbers_are_read_the_way_redis_reads_them() {
    let server = Server::start();
    let mut c = Client::new(&server);
    let mut sort_one = |text: &str| {
        c.call(&[b"DEL", b"one"]);
        assert_eq!(c.call(&[b"RPUSH", b"one", text.as_bytes()]), integer(1));
        c.call(&[b"SORT", b"one"])
    };
    for text in [
        "5",
        "+5",
        "-5",
        ".5",
        "5.",
        "1e3",
        "1E+3",
        "01",
        "-0",
        "inf",
        "-INF",
        "+Infinity",
        "0x10",
        "-0X1f",
        "0x1.8p3",
        "0x.8",
        "0x1p-1074",
        "4.9e-324",
        "9e308",
        "1.0e309",
        "1e-342",
    ] {
        assert_eq!(sort_one(text), values(&[text]), "{text:?}");
    }
    for text in [
        "",
        " 5",
        "5 ",
        "\t5",
        "5\n",
        "5\0",
        "abc",
        "5abc",
        "1e",
        "1_000",
        "1,5",
        "--5",
        ".",
        "nan",
        "-NaN",
        "0x",
        "0x1p",
        "0xg",
        "0x-1",
        "1p3",
        "1e309",
        "-1e400",
        "1e-343",
        "0x1p1024",
        "0x1p-1075",
    ] {
        assert_eq!(sort_one(text), not_a_number(), "{text:?}");
    }
    assert_eq!(
        run(&mut c, "RPUSH mixed 0x10 15 1.6e1 17 inf -inf 0x1p-1 1e3"),
        integer(8)
    );
    assert_eq!(
        run(&mut c, "SORT mixed"),
        values(&["-inf", "0x1p-1", "15", "0x10", "1.6e1", "17", "1e3", "inf"])
    );
}

#[test]
fn alpha_compares_bytes() {
    let server = Server::start();
    let mut c = Client::new(&server);
    let sorted: [&[u8]; 9] = [
        b"",
        b"10",
        b"9",
        b"B",
        b"a",
        b"aa",
        b"b",
        b"\xc3\xa9",
        b"\xff",
    ];
    for index in [4, 8, 0, 2, 7, 3, 6, 1, 5] {
        c.call(&[b"RPUSH", b"list", sorted[index]]);
        c.call(&[b"SADD", b"set", sorted[index]]);
        c.call(&[b"ZADD", b"zset", b"1", sorted[index]]);
    }
    let reversed: Vec<_> = sorted.iter().rev().collect();
    for key in ["list", "set", "zset"] {
        assert_eq!(run(&mut c, &format!("SORT {key} ALPHA")), values(&sorted));
        assert_eq!(
            run(&mut c, &format!("SORT_RO {key} DESC ALPHA")),
            values(&reversed)
        );
        assert_eq!(
            run(&mut c, &format!("SORT {key} ALPHA LIMIT 2 3")),
            values(&sorted[2..5])
        );
    }
    assert_eq!(run(&mut c, "SORT list"), not_a_number());
}

#[test]
fn alpha_stops_at_a_zero_byte_unless_the_result_is_stored() {
    let server = Server::start();
    let mut c = Client::new(&server);
    let in_order: [&[u8]; 4] = [b"b\0", b"a\0b", b"a\0a", b"a"];
    let mut push: Vec<&[u8]> = vec![b"RPUSH", b"list"];
    push.extend(in_order);
    assert_eq!(c.call(&push), integer(4));
    // The three that read as "a" stay in the order of the list, both ways.
    assert_eq!(
        run(&mut c, "SORT list ALPHA"),
        values(&[b"a\0b".as_slice(), b"a\0a", b"a", b"b\0"])
    );
    assert_eq!(run(&mut c, "SORT list ALPHA DESC"), values(&in_order));
    assert_eq!(
        run(&mut c, "SORT list ALPHA LIMIT 1 2"),
        values(&[b"a\0a".as_slice(), b"a"])
    );
    let by_bytes: [&[u8]; 4] = [b"a", b"a\0a", b"a\0b", b"b\0"];
    assert_eq!(run(&mut c, "SORT list ALPHA STORE out"), integer(4));
    assert_eq!(run(&mut c, "LRANGE out 0 -1"), values(&by_bytes));
    assert_eq!(run(&mut c, "SORT list ALPHA DESC STORE out"), integer(4));
    assert_eq!(
        run(&mut c, "LRANGE out 0 -1"),
        values(&by_bytes.iter().rev().collect::<Vec<_>>())
    );

    // Enough ties that a sort which is not stable would mix them up.
    let ties: Vec<_> = (0..100).map(|n| format!("tie\0{}", n * 37 % 100)).collect();
    let mut push = vec![b"RPUSH".to_vec(), b"ties".to_vec()];
    push.extend(ties.iter().map(|tie| tie.clone().into_bytes()));
    assert_eq!(c.call_many(&push), integer(100));
    assert_eq!(run(&mut c, "SORT ties ALPHA"), values(&ties));
    assert_eq!(
        run(&mut c, "SORT ties ALPHA DESC LIMIT 20 50"),
        values(&ties[20..70])
    );

    // Redis has no fixed order for such ties in a set or sorted set, whatever
    // the scores are. Here every byte counts, so the order is always the same.
    let mut add: Vec<&[u8]> = vec![b"ZADD", b"zset"];
    add.extend([b"1".as_slice(), b"a\0b", b"2", b"a", b"3", b"a\0a"]);
    assert_eq!(c.call(&add), integer(3));
    assert_eq!(
        c.call(&[b"SADD", b"set", b"a\0b", b"a", b"a\0a"]),
        integer(3)
    );
    for key in ["set", "zset"] {
        assert_eq!(
            run(&mut c, &format!("SORT {key} ALPHA")),
            values(&by_bytes[..3])
        );
    }
}

#[test]
fn limit_keeps_a_window_of_the_sorted_order() {
    let server = Server::start();
    let mut c = Client::new(&server);
    assert_eq!(run(&mut c, "RPUSH list 3 5 1 4 2"), integer(5));
    let all = ["1", "2", "3", "4", "5"];
    for (limit, expected) in [
        ("0 1", &all[..1]),
        ("1 3", &all[1..4]),
        ("0 0", &[]),
        ("0 -1", &all),
        ("3 -7", &all[3..]),
        ("-1 2", &all[..2]),
        ("-9 -9", &all),
        ("4 9", &all[4..]),
        ("5 1", &[]),
        ("5 -1", &[]),
        ("0 9223372036854775807", &all),
        ("2 9223372036854775807", &all[2..]),
        ("9223372036854775807 1", &[]),
        ("-9223372036854775808 1", &all[..1]),
    ] {
        assert_eq!(
            run(&mut c, &format!("SORT_RO list LIMIT {limit}")),
            values(expected),
            "LIMIT {limit}"
        );
    }
    assert_eq!(run(&mut c, "SORT list DESC LIMIT 1 2"), values(&["4", "3"]));
    // Every element is read, even when none of them is asked for.
    assert_eq!(run(&mut c, "RPUSH list word"), integer(6));
    assert_eq!(run(&mut c, "SORT list LIMIT 0 0"), not_a_number());
    assert_eq!(run(&mut c, "SORT list LIMIT 9 1"), not_a_number());
}

#[test]
fn the_last_of_repeated_options_counts() {
    let server = Server::start();
    let mut c = Client::new(&server);
    assert_eq!(run(&mut c, "RPUSH list 3 1 2"), integer(3));
    for (options, expected) in [
        ("ASC DESC", ["3", "2", "1"].as_slice()),
        ("DESC ASC", &["1", "2", "3"]),
        ("DESC DESC", &["3", "2", "1"]),
        ("ALPHA ALPHA", &["1", "2", "3"]),
        ("LIMIT 0 1 LIMIT 1 2", &["2", "3"]),
    ] {
        assert_eq!(
            run(&mut c, &format!("SORT list {options}")),
            values(expected)
        );
    }
    assert_eq!(run(&mut c, "SORT list STORE a STORE b"), integer(3));
    assert_eq!(run(&mut c, "EXISTS a"), integer(0));
    assert_eq!(run(&mut c, "LRANGE b 0 -1"), values(&["1", "2", "3"]));
    // An operand is never taken for an option.
    assert_eq!(run(&mut c, "SORT list STORE LIMIT"), integer(3));
    assert_eq!(run(&mut c, "LLEN LIMIT"), integer(3));
}

#[test]
fn errors_come_in_the_order_redis_reports_them() {
    let server = Server::start();
    let mut c = Client::new(&server);
    assert_eq!(run(&mut c, "RPUSH list 2 1"), integer(2));
    assert_eq!(run(&mut c, "RPUSH words b a"), integer(2));
    assert_eq!(run(&mut c, "SET string x"), ok());
    assert_eq!(run(&mut c, "HSET hash f v"), integer(1));
    for (command, name) in [("SORT", "sort"), ("SORT_RO", "sort_ro")] {
        assert_eq!(
            run(&mut c, command),
            error(&format!(
                "ERR wrong number of arguments for '{name}' command"
            ))
        );
        for options in [
            "NOPE",
            "1",
            "LIMIT",
            "LIMIT 0",
            "LIMIT x",
            "LIMIT 0 1 2",
            "STORE",
            "BY",
            "GET",
            "NOPE LIMIT x 1",
        ] {
            for key in ["list", "string", "missing"] {
                assert_eq!(
                    run(&mut c, &format!("{command} {key} {options}")),
                    error("ERR syntax error"),
                    "{command} {key} {options}"
                );
            }
        }
        for options in [
            "LIMIT x 1",
            "LIMIT 0 x",
            "LIMIT 01 1",
            "LIMIT +1 1",
            "LIMIT 0 9223372036854775808",
            "LIMIT x 1 NOPE",
        ] {
            for key in ["list", "string", "missing"] {
                assert_eq!(
                    run(&mut c, &format!("{command} {key} {options}")),
                    not_an_integer(),
                    "{command} {key} {options}"
                );
            }
        }
        for option in ["BY", "GET"] {
            for key in ["list", "string", "missing"] {
                assert_eq!(
                    run(&mut c, &format!("{command} {key} {option} weight_*")),
                    error(&format!("ERR SORT {option} is not supported by ReRu"))
                );
            }
        }
        for key in ["string", "hash"] {
            assert_eq!(run(&mut c, &format!("{command} {key}")), wrong_type());
            assert_eq!(
                run(&mut c, &format!("{command} {key} ALPHA LIMIT 0 0")),
                wrong_type()
            );
        }
        assert_eq!(run(&mut c, &format!("{command} words")), not_a_number());
    }
    for key in ["list", "string", "missing"] {
        assert_eq!(
            run(&mut c, &format!("SORT_RO {key} STORE out")),
            error("ERR syntax error")
        );
    }
    assert_eq!(run(&mut c, "EXISTS out"), integer(0));
}

#[test]
fn store_replaces_the_destination() {
    let server = Server::start();
    let mut c = Client::new(&server);
    assert_eq!(run(&mut c, "RPUSH list 3 1 2"), integer(3));
    assert_eq!(run(&mut c, "SET out old EX 100"), ok());
    assert_eq!(run(&mut c, "SORT list STORE out"), integer(3));
    assert_eq!(run(&mut c, "LRANGE out 0 -1"), values(&["1", "2", "3"]));
    assert_eq!(run(&mut c, "TTL out"), integer(-1));
    assert_eq!(
        run(&mut c, "SORT list STORE out DESC LIMIT 0 2"),
        integer(2)
    );
    assert_eq!(run(&mut c, "LRANGE out 0 -1"), values(&["3", "2"]));

    // A failed SORT leaves the destination and its TTL alone.
    assert_eq!(run(&mut c, "EXPIRE out 100"), integer(1));
    assert_eq!(run(&mut c, "RPUSH words b a"), integer(2));
    assert_eq!(run(&mut c, "SORT words STORE out"), not_a_number());
    assert_eq!(run(&mut c, "HSET hash f v"), integer(1));
    assert_eq!(run(&mut c, "SORT hash STORE out"), wrong_type());
    assert_eq!(run(&mut c, "LRANGE out 0 -1"), values(&["3", "2"]));
    assert!(matches!(run(&mut c, "TTL out"), Reply::Integer(ttl) if ttl > 0));

    // An empty result deletes the destination.
    assert_eq!(run(&mut c, "SORT list LIMIT 5 1 STORE out"), integer(0));
    assert_eq!(run(&mut c, "EXISTS out"), integer(0));
    assert_eq!(run(&mut c, "SET out old"), ok());
    assert_eq!(run(&mut c, "SORT missing STORE out"), integer(0));
    assert_eq!(run(&mut c, "EXISTS out"), integer(0));

    // The destination may be the source, whatever its type.
    assert_eq!(run(&mut c, "ZADD zset 1 b 2 a"), integer(2));
    for (key, sorted) in [("list", ["1", "2", "3"].as_slice()), ("zset", &["a", "b"])] {
        assert_eq!(run(&mut c, &format!("EXPIRE {key} 100")), integer(1));
        assert_eq!(
            run(&mut c, &format!("SORT {key} ALPHA STORE {key}")),
            integer(sorted.len() as i64)
        );
        assert_eq!(run(&mut c, &format!("LRANGE {key} 0 -1")), values(sorted));
        assert_eq!(run(&mut c, &format!("TTL {key}")), integer(-1));
    }
}

#[test]
fn store_invalidates_watches_and_wakes_blocked_clients() {
    let server = Server::start();
    let mut c = Client::new(&server);
    let mut watcher = Client::new(&server);
    assert_eq!(run(&mut c, "RPUSH list 3 1 2"), integer(3));
    for (watched, command, aborts) in [
        ("out", "SORT list STORE out", true),
        ("out", "SORT list STORE out", true),
        ("list", "SORT list STORE out", false),
        ("list", "SORT list", false),
        ("out", "SORT missing STORE out", true),
        ("out", "SORT missing STORE out", false),
    ] {
        assert_eq!(run(&mut watcher, &format!("WATCH {watched}")), ok());
        run(&mut c, command);
        assert_eq!(run(&mut watcher, "MULTI"), ok());
        let expected = if aborts {
            Reply::Array(None)
        } else {
            array(vec![])
        };
        assert_eq!(
            run(&mut watcher, "EXEC"),
            expected,
            "WATCH {watched}, {command}"
        );
    }

    watcher.send(&[b"BLPOP", b"out", b"0"]);
    let deadline = Instant::now() + Duration::from_secs(2);
    while !matches!(run(&mut c, "INFO clients"), Reply::Bulk(Some(report))
        if String::from_utf8_lossy(&report).contains("blocked_clients:1"))
    {
        assert!(Instant::now() < deadline, "BLPOP did not block");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(run(&mut c, "SORT list STORE out"), integer(3));
    assert_eq!(watcher.read(), values(&["out", "1"]));
    assert_eq!(run(&mut c, "LRANGE out 0 -1"), values(&["2", "3"]));
}

#[test]
fn sort_runs_inside_transactions() {
    let server = Server::start();
    let mut c = Client::new(&server);
    let mut watcher = Client::new(&server);
    assert_eq!(run(&mut c, "RPUSH list 3 1 2"), integer(3));
    assert_eq!(run(&mut c, "WATCH list out"), ok());
    assert_eq!(run(&mut watcher, "WATCH out"), ok());
    assert_eq!(run(&mut c, "MULTI"), ok());
    for command in [
        "RPUSH list 0",
        "SORT list DESC STORE out",
        "LRANGE out 0 -1",
        "SORT_RO list LIMIT 0 1",
        "SORT list NOPE",
        "SORT_RO list STORE out",
    ] {
        assert_eq!(run(&mut c, command), queued());
    }
    assert_eq!(
        run(&mut c, "EXEC"),
        array(vec![
            integer(4),
            integer(4),
            values(&["3", "2", "1", "0"]),
            values(&["0"]),
            error("ERR syntax error"),
            error("ERR syntax error"),
        ])
    );
    // The STORE inside EXEC counts as a write for everyone who watches it.
    assert_eq!(run(&mut watcher, "MULTI"), ok());
    assert_eq!(run(&mut watcher, "SORT list STORE out"), queued());
    assert_eq!(run(&mut watcher, "EXEC"), Reply::Array(None));

    assert_eq!(run(&mut c, "MULTI"), ok());
    assert_eq!(
        run(&mut c, "SORT"),
        error("ERR wrong number of arguments for 'sort' command")
    );
    assert_eq!(
        run(&mut c, "EXEC"),
        error("EXECABORT Transaction discarded because of previous errors.")
    );
}

#[test]
fn store_looks_atomic_while_the_source_grows() {
    const ELEMENTS: i64 = 20_000;
    let server = Server::start();
    let mut sorter = Client::with_read_timeout(&server, Duration::from_secs(30));
    let mut writer = Client::with_read_timeout(&server, Duration::from_secs(30));
    let mut push = vec![b"RPUSH".to_vec(), b"source".to_vec()];
    // 7919 is prime, so this visits every number once, out of order.
    push.extend((0..ELEMENTS).map(|n| (n * 7919 % ELEMENTS).to_string().into_bytes()));
    assert_eq!(writer.call_many(&push), integer(ELEMENTS));

    sorter.send(&[b"SORT", b"source", b"STORE", b"sorted"]);
    // While the destination is missing the SORT has not happened yet for this
    // client, so whatever it pushes until then has to be in the stored list.
    let mut pushed = 0;
    loop {
        assert_eq!(run(&mut writer, "MULTI"), ok());
        assert_eq!(run(&mut writer, "EXISTS sorted"), queued());
        assert_eq!(run(&mut writer, "RPUSH source -1"), queued());
        let reply = run(&mut writer, "EXEC");
        if reply == array(vec![integer(1), integer(ELEMENTS + pushed + 1)]) {
            break;
        }
        pushed += 1;
        assert_eq!(reply, array(vec![integer(0), integer(ELEMENTS + pushed)]));
    }
    assert_eq!(sorter.read(), integer(ELEMENTS + pushed));
    assert_eq!(run(&mut writer, "LLEN sorted"), integer(ELEMENTS + pushed));
    assert_eq!(
        run(&mut writer, &format!("LRANGE sorted {pushed} {pushed}")),
        values(&["0"])
    );
}

#[test]
fn store_survives_an_aof_restart() {
    let path = common::temp_path("reru-sort", ".aof");
    let expected = values(&[b"a".as_slice(), b"a\0a", b"a\0b"]);
    {
        let server = Server::start_with(&["--appendonly", path.to_str().unwrap()]);
        let mut c = Client::new(&server);
        assert_eq!(
            c.call(&[b"SADD", b"set", b"a\0b", b"a", b"a\0a"]),
            integer(3)
        );
        assert_eq!(run(&mut c, "SORT set ALPHA STORE out"), integer(3));
        assert_eq!(run(&mut c, "SET gone x"), ok());
        assert_eq!(run(&mut c, "SORT missing STORE gone"), integer(0));
        assert_eq!(run(&mut c, "LRANGE out 0 -1"), expected);
    }
    {
        let server = Server::start_with(&["--appendonly", path.to_str().unwrap()]);
        let mut c = Client::new(&server);
        assert_eq!(run(&mut c, "LRANGE out 0 -1"), expected);
        assert_eq!(run(&mut c, "EXISTS gone"), integer(0));
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn a_replica_gets_the_stored_list_and_only_runs_sort_ro() {
    let primary = Server::start();
    let mut writer = Client::new(&primary);
    let port = primary.port.to_string();
    let replica = Server::start_with(&["--replicaof", "127.0.0.1", &port]);
    let mut reader = Client::new(&replica);
    assert_eq!(run(&mut writer, "SADD set 1 1.0 01 2"), integer(4));
    assert_eq!(run(&mut writer, "SORT set DESC STORE out"), integer(4));
    let expected = values(&["2", "1.0", "1", "01"]);
    let deadline = Instant::now() + Duration::from_secs(3);
    while run(&mut reader, "LRANGE out 0 -1") != expected {
        assert!(Instant::now() < deadline, "replica did not get the list");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(run(&mut reader, "SORT_RO set DESC"), expected);
    // Redis flags SORT as a write whether or not it stores.
    for command in ["SORT set", "SORT set STORE out"] {
        assert_eq!(
            run(&mut reader, command),
            error("READONLY You can't write against a read only replica.")
        );
    }
}

#[test]
fn store_respects_noeviction() {
    let server = Server::start();
    let mut c = Client::new(&server);
    let mut watcher = Client::new(&server);
    assert_eq!(run(&mut c, "RPUSH list 3 1 2"), integer(3));
    assert_eq!(run(&mut c, "SET out old"), ok());
    assert_eq!(run(&mut c, "CONFIG SET maxmemory 1"), ok());
    assert_eq!(run(&mut watcher, "WATCH out"), ok());
    assert_eq!(
        run(&mut c, "SORT list STORE out"),
        error("OOM command not allowed when used memory > 'maxmemory'.")
    );
    assert_eq!(run(&mut c, "GET out"), bulk("old"));
    assert_eq!(run(&mut c, "SORT_RO list"), values(&["1", "2", "3"]));
    assert_eq!(run(&mut watcher, "MULTI"), ok());
    assert_eq!(run(&mut watcher, "EXEC"), array(vec![]));
    // Deleting frees memory, so it is still allowed.
    assert_eq!(run(&mut c, "SORT missing STORE out"), integer(0));
    assert_eq!(run(&mut c, "EXISTS out"), integer(0));
}

#[test]
fn sorting_counts_as_an_access_for_lru() {
    // Two of these one-element lists fit, a third does not.
    let server = Server::start_with(&["--maxmemory", "400", "--maxmemory-policy", "allkeys-lru"]);
    let mut c = Client::new(&server);
    let number = "1".repeat(100);
    for command in ["SORT", "SORT_RO"] {
        assert_eq!(run(&mut c, "FLUSHALL"), ok());
        for key in ["first", "second"] {
            assert_eq!(run(&mut c, &format!("RPUSH {key} {number}")), integer(1));
        }
        assert_eq!(run(&mut c, &format!("{command} first")), values(&[&number]));
        assert_eq!(run(&mut c, &format!("RPUSH third {number}")), integer(1));
        assert_eq!(run(&mut c, "EXISTS first"), integer(1));
        assert_eq!(run(&mut c, "EXISTS second"), integer(0));
    }
}

#[test]
fn commandstats_count_the_time_spent_sorting() {
    let server = Server::start();
    let mut c = Client::with_read_timeout(&server, Duration::from_secs(30));
    let mut push = vec![b"RPUSH".to_vec(), b"list".to_vec()];
    push.extend((0..20_000).map(|n: i64| (n * 7919 % 20_000).to_string().into_bytes()));
    assert_eq!(c.call_many(&push), integer(20_000));
    assert_eq!(run(&mut c, "SORT list LIMIT 0 1"), values(&["0"]));
    let Reply::Bulk(Some(report)) = run(&mut c, "INFO commandstats") else {
        panic!("expected an INFO report")
    };
    let report = String::from_utf8(report).unwrap();
    let usec: u64 = report
        .lines()
        .find_map(|line| line.strip_prefix("cmdstat_sort:calls=1,usec="))
        .and_then(|rest| rest.split(',').next())
        .unwrap_or_else(|| panic!("no SORT row in {report}"))
        .parse()
        .unwrap();
    assert!(usec > 100, "sorting 20,000 elements took {usec} usec");
}
