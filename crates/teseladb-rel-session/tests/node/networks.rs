//! The conditions of an index that the operators of subnets give. The plans and the answers are those of a server of the reference.

use crate::statements::Client;

#[test]
fn the_operators_of_subnets_read_a_part_of_an_index() {
    let mut c = Client::new();
    let mut check = |text: &str, answer: &[&str]| {
        let given = c.send(text);
        let lines: Vec<&str> = given.lines().filter(|line| !line.starts_with('[')).collect();
        assert_eq!(lines, answer, "{text}");
    };
    check("create table nets (id int, i inet, c cidr)", &[]);
    check(
        "insert into nets select n, ('10.' || n / 256 || '.' || n % 256 || '.1/24')::inet, ('10.' || n / 256 || '.' || n % 256 || '.0/24')::cidr from generate_series(0, 599) n",
        &[],
    );
    check(
        "insert into nets values (1000, '10.1.0.0/16', '10.1.0.0/16'), (1001, '::1', '::/64'), (1002, '10.1.0.7', null)",
        &[],
    );
    check("create index nets_i on nets (i)", &[]);
    check("create index nets_c on nets (c)", &[]);
    check("set enable_seqscan = off", &[]);
    check("set enable_bitmapscan = off", &[]);
    check(
        "explain (costs off) select id from nets where i << '10.1.0.0/16'",
        &[
            "QUERY PLAN",
            "Index Scan using nets_i on nets",
            "  Index Cond: ((i > '10.1.0.0/16'::inet) AND (i <= '10.1.255.255'::inet))",
            "  Filter: (i << '10.1.0.0/16'::inet)",
        ],
    );
    check(
        "explain (costs off) select id from nets where i <<= '10.1.0.0/16'",
        &[
            "QUERY PLAN",
            "Index Scan using nets_i on nets",
            "  Index Cond: ((i >= '10.1.0.0/16'::inet) AND (i <= '10.1.255.255'::inet))",
            "  Filter: (i <<= '10.1.0.0/16'::inet)",
        ],
    );
    check(
        "explain (costs off) select id from nets where '10.1.0.9/16' >> i",
        &[
            "QUERY PLAN",
            "Index Scan using nets_i on nets",
            "  Index Cond: ((i > '10.1.0.0/16'::inet) AND (i <= '10.1.255.255'::inet))",
            "  Filter: ('10.1.0.9/16'::inet >> i)",
        ],
    );
    check(
        "explain (costs off) select id from nets where '::/64' >>= i",
        &[
            "QUERY PLAN",
            "Index Scan using nets_i on nets",
            "  Index Cond: ((i >= '::/64'::inet) AND (i <= '::ffff:ffff:ffff:ffff'::inet))",
            "  Filter: ('::/64'::inet >>= i)",
        ],
    );
    check(
        "explain (costs off) select id from nets where c <<= '10.1.0.0/16'",
        &[
            "QUERY PLAN",
            "Index Scan using nets_c on nets",
            "  Index Cond: (((c)::inet >= '10.1.0.0/16'::inet) AND ((c)::inet <= '10.1.255.255'::inet))",
            "  Filter: ((c)::inet <<= '10.1.0.0/16'::inet)",
        ],
    );
    check(
        "explain (costs off) select id from nets where network_subeq(i, '10.1.2.0/24')",
        &[
            "QUERY PLAN",
            "Index Scan using nets_i on nets",
            "  Index Cond: ((i >= '10.1.2.0/24'::inet) AND (i <= '10.1.2.255'::inet))",
            "  Filter: network_subeq(i, '10.1.2.0/24'::inet)",
        ],
    );
    check(
        "explain (costs off) select id from nets where i << null",
        &["QUERY PLAN", "Result", "  Replaces: Scan on nets", "  One-Time Filter: false"],
    );
    check("set enable_seqscan = on", &[]);
    check(
        "explain (costs off) select id from nets where i >> '10.1.0.0/16'",
        &["QUERY PLAN", "Seq Scan on nets", "  Filter: (i >> '10.1.0.0/16'::inet)"],
    );
    check(
        "explain (costs off) select id from nets where i << c",
        &["QUERY PLAN", "Seq Scan on nets", "  Filter: (i << (c)::inet)"],
    );
    check("set enable_seqscan = off", &[]);
    check(
        "select count(*), min(id), max(id) from nets where i << '10.1.0.0/16'",
        &["count|min|max", "257|256|1002"],
    );
    check(
        "select count(*), min(id), max(id) from nets where i <<= '10.1.0.0/16'",
        &["count|min|max", "258|256|1002"],
    );
    check(
        "select count(*), min(id), max(id) from nets where '::/64' >>= i",
        &["count|min|max", "1|1001|1001"],
    );
    check("select id from nets where network_subeq(i, '10.1.2.0/24')", &["id", "258"]);
}
