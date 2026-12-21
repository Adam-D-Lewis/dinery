//! The read-only check the Postgres proxy runs on every statement of a
//! read-only credential (`pg_proxy::read_only_check`): what only reads
//! passes; anything that writes or changes what the session may do is
//! refused, however it is quoted or hidden.

use dine::pg_proxy::read_only_check;

#[test]
fn reads_pass() {
    for sql in [
        "select 1",
        "SELECT * FROM notes WHERE body = 'delete; insert'",
        "select $$ update everything $$ as body",
        "select $tag$ drop table x; $tag$",
        "select E'it\\'s; delete from notes'",
        "/* delete /* nested */ insert */ select 1",
        "-- delete from notes\nselect 1",
        "(select 1) union (select 2)",
        "with t as (select 1) select * from t",
        "explain analyze select * from notes",
        "show search_path",
        "set search_path = public; set time zone 'UTC'; reset application_name",
        "begin; select 1; commit",
        "begin read only",
        "select \"update\" from notes",
        "",
        ";;",
    ] {
        assert_eq!(read_only_check(sql), Ok(()), "{sql}");
    }
}

#[test]
fn writes_and_session_changes_are_refused() {
    for sql in [
        "insert into notes values (1)",
        "select 1; update notes set body = ''",
        "select $$x$$; delete from notes",
        "select E'\\''; delete from notes",
        "with gone as (delete from notes returning 1) select 1",
        "select * into t from notes",
        "explain analyze delete from notes",
        "select set_config('default_transaction_read_only', 'off', false)",
        "set session characteristics as transaction read write",
        "set transaction read write",
        "set role admin",
        "reset all",
        "start transaction read write",
        "copy notes to stdout",
        "drop table notes",
        "do $$ begin perform 1; end $$",
        "execute plan_a",
        "call proc()",
    ] {
        let e = read_only_check(sql).expect_err(sql);
        assert!(!e.is_empty(), "{sql}");
    }
}

// CRED-5: a function named as a quoted identifier is the same function.
// Postgres folds an unquoted name to lower case, so "set_config" is
// set_config; a Unicode-escaped name (U&"...") could spell any name, so it
// is refused outright. A quoted column that merely looks like a keyword
// still reads.
#[test]
fn quoted_names_do_not_hide_forbidden_calls() {
    for sql in [
        "SELECT \"set_config\"('default_transaction_read_only','off',false)",
        "select pg_catalog.\"set_config\"('default_transaction_read_only','off',false)",
        "select \"dblink_exec\"('host=x', 'delete from notes')",
        "select \"lo_export\"(1, '/tmp/x')",
        "select \"lo_import\"('/etc/passwd')",
        "select \"dblink\"('host=x', 'select 1')",
        "select U&\"\\0073et_config\"('default_transaction_read_only','off',false)",
        "select u&\"d\\0062link_exec\"('host=x', 'delete from notes')",
    ] {
        let e = read_only_check(sql).expect_err(sql);
        assert!(!e.is_empty(), "{sql}");
    }
    for sql in [
        "select \"update\", \"Set_Config\" from notes",
        "select \"a\"\"b\" from notes",
    ] {
        assert_eq!(read_only_check(sql), Ok(()), "{sql}");
    }
}
