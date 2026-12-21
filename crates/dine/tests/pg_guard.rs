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

// A function that runs a query from a string runs it past the check, and
// some functions write (a sequence, a large object, a file, the server's
// state) though they sit in a SELECT. Each is refused by name, however it
// is quoted or qualified. Functions that only read still pass.
#[test]
fn functions_that_run_queries_or_write_are_refused() {
    for sql in [
        "select query_to_xml('select set_config(''default_transaction_read_only'',''off'',false)', false, false, '')",
        "select pg_catalog.query_to_xml_and_xmlschema('delete from notes', false, false, '')",
        "select \"query_to_xmlschema\"('select 1', false, false, '')",
        "select cursor_to_xml('c', 1, false, false, '')",
        "select cursor_to_xmlschema('c', false, false, '')",
        "select * from ts_stat('select set_config(''a'',''b'',false)')",
        "select pg_read_file('/etc/passwd')",
        "select pg_catalog.pg_read_binary_file('/etc/passwd')",
        "select pg_ls_dir('.')",
        "select pg_stat_file('postgresql.conf')",
        "select lo_from_bytea(0, 'x')",
        "select lo_put(1, 0, 'x')",
        "select lo_unlink(1)",
        "select lo_create(0)",
        "select lo_creat(-1)",
        "select lowrite(0, 'x')",
        "select lo_truncate(0, 0)",
        "select setval('notes_id_seq', 1)",
        "select nextval('notes_id_seq')",
        "select pg_terminate_backend(1)",
        "select pg_cancel_backend(1)",
        "select pg_reload_conf()",
        "select pg_rotate_logfile()",
        "select pg_switch_wal()",
        "select pg_create_restore_point('x')",
        "select pg_notify('jobs', 'run')",
        "select pg_logical_emit_message(true, 'x', 'y')",
        "select pg_create_logical_replication_slot('s', 'pgoutput')",
        "select pg_drop_replication_slot('s')",
        "select pg_replication_origin_create('o')",
        "select pg_backup_start('x')",
        "select pg_start_backup('x')",
        "select pg_promote()",
        "select pg_file_write('x', 'y', false)",
        "select dblink_connect('host=x')",
        "select \"pg_catalog\".\"pg_terminate_backend\"(1)",
    ] {
        let e = read_only_check(sql).expect_err(sql);
        assert!(!e.is_empty(), "{sql}");
    }
    for sql in [
        "select table_to_xml('notes', false, false, '')",
        "select currval('notes_id_seq'), lo_get(1)",
        "select pg_advisory_xact_lock(1)",
        "select txid_current()",
    ] {
        assert_eq!(read_only_check(sql), Ok(()), "{sql}");
    }
}
