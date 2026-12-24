//! The names the clients of the relational layer read and check (D-247).

/// The product, as `version()` begins and as the drivers look for it.
pub const PRODUCT: &str = "PostgreSQL";
/// The same in lower case: the default database and role, the prefix of its functions.
pub const PRODUCT_LOWER: &str = "postgres";
/// The short name.
pub const PRODUCT_SHORT: &str = "Postgres";
/// The version the clients are told.
pub const VERSION: &str = "19.0";
/// `server_version_num`.
pub const VERSION_NUM: i32 = 190_000;
/// The folder of each tablespace where its databases are, with the version of the catalogs.
pub const TABLESPACE_VERSION_DIRECTORY: &str = "PG_19_202610061";
/// The protocol a client that starts TLS at once agrees on (ALPN).
pub const ALPN: &str = "postgresql";
/// How the text of a connection begins when it is a URI, the long form first.
pub const URI_PREFIXES: &[&str; 2] = &["postgresql://", "postgres://"];
/// The error for a feature that a publisher does not have because its version is older, after what could not be done.
pub const OLD_PUBLISHER: &str = "if the publisher is running a version earlier than PostgreSQL 19";
/// The dictionary of synonyms that comes as a sample, as its file has it.
pub const SYNONYM_SAMPLE: &str =
    "postgres\tpgsql\npostgresql\tpgsql\npostgre\tpgsql\ngogle\tgoogl\nindices\tindex*\n";
/// What a binary file of `COPY` starts with.
pub const COPY_SIGNATURE: &[u8; 11] = b"PGCOPY\n\xff\r\n\0";
/// The function that checks the options of a server of the same kind.
pub const SERVER_OPTIONS_VALIDATOR: &str = "postgresql_fdw_validator";

/// The extension that reads and changes the tables of other servers of the same kind.
pub mod foreign_db {
    /// Its name, the one of its wrapper and the one of its library.
    pub const NAME: &str = "postgres_fdw";
    /// What the names of its configuration variables start with, and its only one.
    pub const APPLICATION_NAME: &str = "postgres_fdw.application_name";
    /// Its control file.
    pub const CONTROL: &str = concat!(
        "# postgres_fdw extension\n",
        "comment = 'foreign-data wrapper for remote PostgreSQL servers'\n",
        "default_version = '1.3'\n",
        "module_pathname = '$libdir/postgres_fdw'\n",
        "relocatable = true\n"
    );
    /// Its scripts.
    pub const SCRIPTS: &[(&str, &str)] = &[
        (
            "1.0",
            concat!(
                "-- complain if script is sourced in psql, rather than via CREATE EXTENSION\n",
                "\\echo Use \"CREATE EXTENSION postgres_fdw\" to load this file. \\quit\n",
                "CREATE FUNCTION postgres_fdw_handler()\n",
                "RETURNS fdw_handler\n",
                "AS 'MODULE_PATHNAME'\n",
                "LANGUAGE C STRICT;\n",
                "CREATE FUNCTION postgres_fdw_validator(text[], oid)\n",
                "RETURNS void\n",
                "AS 'MODULE_PATHNAME'\n",
                "LANGUAGE C STRICT;\n",
                "CREATE FOREIGN DATA WRAPPER postgres_fdw\n",
                "  HANDLER postgres_fdw_handler\n",
                "  VALIDATOR postgres_fdw_validator;\n"
            ),
        ),
        (
            "1.0--1.1",
            concat!(
                "-- complain if script is sourced in psql, rather than via ALTER EXTENSION\n",
                "\\echo Use \"ALTER EXTENSION postgres_fdw UPDATE TO '1.1'\" to load this file. \\quit\n",
                "CREATE FUNCTION postgres_fdw_get_connections (OUT server_name text,\n",
                "    OUT valid boolean)\n",
                "RETURNS SETOF record\n",
                "AS 'MODULE_PATHNAME'\n",
                "LANGUAGE C STRICT PARALLEL RESTRICTED;\n",
                "CREATE FUNCTION postgres_fdw_disconnect (text)\n",
                "RETURNS bool\n",
                "AS 'MODULE_PATHNAME'\n",
                "LANGUAGE C STRICT PARALLEL RESTRICTED;\n",
                "CREATE FUNCTION postgres_fdw_disconnect_all ()\n",
                "RETURNS bool\n",
                "AS 'MODULE_PATHNAME'\n",
                "LANGUAGE C STRICT PARALLEL RESTRICTED;\n"
            ),
        ),
        (
            "1.1--1.2",
            concat!(
                "-- complain if script is sourced in psql, rather than via ALTER EXTENSION\n",
                "\\echo Use \"ALTER EXTENSION postgres_fdw UPDATE TO '1.2'\" to load this file. \\quit\n",
                "/* First we have to remove it from the extension */\n",
                "ALTER EXTENSION postgres_fdw DROP FUNCTION postgres_fdw_get_connections ();\n",
                "/* Then we can drop it */\n",
                "DROP FUNCTION postgres_fdw_get_connections ();\n",
                "CREATE FUNCTION postgres_fdw_get_connections (\n",
                "    IN check_conn boolean DEFAULT false, OUT server_name text,\n",
                "    OUT user_name text, OUT valid boolean, OUT used_in_xact boolean,\n",
                "    OUT closed boolean, OUT remote_backend_pid int4)\n",
                "RETURNS SETOF record\n",
                "AS 'MODULE_PATHNAME', 'postgres_fdw_get_connections_1_2'\n",
                "LANGUAGE C STRICT PARALLEL RESTRICTED;\n"
            ),
        ),
        (
            "1.2--1.3",
            concat!(
                "-- complain if script is sourced in psql, rather than via ALTER EXTENSION\n",
                "\\echo Use \"ALTER EXTENSION postgres_fdw UPDATE TO '1.3'\" to load this file. \\quit\n",
                "-- takes internal parameter to prevent calling from SQL\n",
                "CREATE FUNCTION postgres_fdw_connection(oid, oid, internal)\n",
                "RETURNS text\n",
                "AS 'MODULE_PATHNAME'\n",
                "LANGUAGE C STRICT PARALLEL RESTRICTED;\n",
                "ALTER FOREIGN DATA WRAPPER postgres_fdw CONNECTION postgres_fdw_connection;\n"
            ),
        ),
    ];
    /// The function that gives its routines.
    pub const HANDLER: &str = "postgres_fdw_handler";
    /// The function that checks its options.
    pub const VALIDATOR: &str = "postgres_fdw_validator";
    /// The function that gives the open connections, in the first version that had it.
    pub const CONNECTIONS: &str = "postgres_fdw_get_connections";
    /// The same in the last version.
    pub const CONNECTIONS_1_2: &str = "postgres_fdw_get_connections_1_2";
    /// The function that closes the connections to a server.
    pub const DISCONNECT: &str = "postgres_fdw_disconnect";
    /// The function that closes all of them.
    pub const DISCONNECT_ALL: &str = "postgres_fdw_disconnect_all";
    /// The function that gives the text of a connection, for a subscription.
    pub const CONNECTION: &str = "postgres_fdw_connection";
    /// The error of `PREPARE TRANSACTION` after a change of a foreign table.
    pub const CANNOT_PREPARE: &str =
        "cannot PREPARE a transaction that has operated on postgres_fdw foreign tables";
    /// The name of the style of the intervals that every server understands, as an order gives it.
    pub const INTERVALS: &str = "SET intervalstyle = postgres";
}
/// The names of the XML of `EXPLAIN`.
pub const EXPLAIN_NAMESPACE: &str = "http://www.postgresql.org/2009/explain";
/// The description of the collation `mn-MN-x-icu`.
pub const MONGOLIAN_LOCALE: &str = "Mongolian (Mongolia)";
