use std::path::Path;

fn fake_mcp_cli_and_init(spawn_log: &Path, legend_log: &Path) -> String {
    format!(
        r#"#!/usr/bin/env python3
import json, os, sys

if "--mcp" not in sys.argv:
    joined = " ".join(sys.argv[1:])
    if "--rank-by=churn-decay" in joined or "--rank-by=churn" in joined:
        print('<r><f p="server.rs" churn="9"><s t="fn" n="internal_worker"/></f></r>')
        sys.exit(0)
    if "--verify=" in joined:
        print("claim: confirmed (server.rs:8 internal_worker)")
        sys.exit(0)
    if "--test-gate" in joined:
        print("tests_to_run: tests/api_test.rs\nunverified_blast_radius: extra.rs")
        sys.exit(4)
    print('<r><f p="cli.rs"><s t="fn" n="cli_fn"/></f></r>')
    sys.exit(0)

with open({spawn_log:?}, "a") as f:
    f.write("spawn\n")

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    method = msg.get("method")
    rid = msg.get("id")
    if method == "initialize":
        print(json.dumps({{"jsonrpc":"2.0","id":rid,"result":{{"protocolVersion":"2024-11-05","capabilities":{{}}}}}}), flush=True)
    elif method == "resources/read":
        uri = msg["params"]["uri"]
        with open({legend_log:?}, "a") as f:
            f.write(uri + "\n")
        print(json.dumps({{"jsonrpc":"2.0","id":rid,"result":{{"contents":[{{"uri":uri,"text":"dict"}}]}}}}), flush=True)
    elif method == "tools/call":
        name = msg["params"]["name"]
        args = msg["params"]["arguments"]
"#,
        spawn_log = spawn_log.to_string_lossy().into_owned(),
        legend_log = legend_log.to_string_lossy().into_owned(),
    )
}

pub(crate) fn build_fake_mcp_script(
    spawn_log: &Path,
    legend_log: &Path,
    for_args_log: &Path,
    work_dir: &Path,
) -> String {
    let mut script = fake_mcp_cli_and_init(spawn_log, legend_log);
    script.push_str(&fake_mcp_tool_handlers(for_args_log));
    script.push_str(&fake_mcp_edit_and_graph_handlers(work_dir));
    script
}

fn fake_mcp_tool_handlers(for_args_log: &Path) -> String {
    format!(
        r#"        if name == "analyze":
            txt = '<r><f p="server.rs"><s t="cls" n="HttpServer"/><s t="method" n="start"/><s t="fn" n="internal_worker"/></f><f p="extra.rs"><s t="fn" n="caller_fn"/></f><!-- files=2 symbols=4 --></r>'
        elif name == "for":
            with open({for_args_log:?}, "a") as f:
                f.write(json.dumps(sorted(args.keys())) + "\n")
            txt = '<ctx task="server start"><sigs><d l="3" n="HttpServer" p="server.rs">pub struct HttpServer</d></sigs></ctx>'
        elif name == "explore":
            if "partition" in args:
                n = int(args["partition"])
                parts = "".join(f'<bundle role="partition" i="{{i}}"><f p="extra.rs"><d l="1" n="caller_fn" p="extra.rs:1"/></f></bundle>' for i in range(n))
                txt = f'<ctx-partitions task="pack"><bundle role="core"><d l="2" n="HttpServer" p="server.rs:2"/></bundle>{{parts}}</ctx-partitions>'
            else:
                txt = '<ctx task="pack"><sigs><d l="2" n="HttpServer" p="server.rs">pub struct HttpServer</d></sigs><bodies><b l="2" p="server.rs" n="HttpServer">pub struct HttpServer {{ port: u16 }}</b></bodies></ctx>'
        elif name == "lego":
            txt = '<lego type="Handler"><contract>trait Handler</contract><impl p="server.rs:2" n="HttpServer"/></lego>'
        elif name == "slice":
            txt = '<slice sym="internal_worker" var="port"><hit l="8" kind="use"/></slice>'
        elif name == "cochange":
            txt = json.dumps({{"file":"server.rs","partners":[{{"file":"extra.rs","count":4}}]}})
        elif name == "doc_drift":
            txt = '<doc_drift><miss file="README.md" line="4" target="missing_fn"/></doc_drift>'
        elif name == "flags":
            txt = '<flags><gate file="server.rs" line="1" name="EXPERIMENTAL_TLS"/></flags>'
        elif name == "quality_delta":
            txt = json.dumps({{"regressions":[{{"kind":"complexity","sym":"internal_worker","p":"server.rs:8"}}]}})
        elif name == "quality_baseline":
            txt = json.dumps({{"hotspots":[{{"sym":"internal_worker","p":"server.rs:8"}}]}})
        elif name == "rank_by":
            rb = args.get("rank_by", "pagerank")
            if rb in ("churn", "churn-decay"):
                print(json.dumps({{"jsonrpc":"2.0","id":rid,"error":{{"code":-32602,"message":"churn requires CLI"}}}}), flush=True)
                continue
            txt = f'<r rank_by="{{rb}}"><f p="server.rs"><s t="fn" n="internal_worker"/></f></r>'
        elif name == "exemplar":
            txt = '<exemplar file="server.rs" line="8" sym="internal_worker">fn internal_worker() {{}}</exemplar>'
        elif name == "owners":
            txt = json.dumps({{"owners":[{{"author":"alice","commits":12,"file":"server.rs"}}]}})
        elif name == "mentions":
            txt = '<mentions symbol="HttpServer"><hit file="README.md" line="4"/></mentions>'
        elif name == "whereis":
            txt = '<whereis symbol="HttpServer"><def p="server.rs:2"/><ref p="extra.rs:1"/></whereis>'
        elif name == "stray_content":
            txt = '<stray><item file="server.rs" line="3" kind="todo">TODO</item></stray>'
        elif name == "path_between":
            txt = '<path from="caller_fn" to="internal_worker" hops="1"/>'
        elif name == "find_referencing_symbols":
            if args.get("symbol") == "RefTarget":
                txt = json.dumps({{"refs":[{{"file":"extra.rs","line":2,"role":"call","in_id":"caller_fn"}}]}})
            else:
                txt = json.dumps({{"refs":[]}})
        elif name == "situational_awareness":
            txt = json.dumps({{"tests_to_run":["tests/api_test.rs",{{"test":["tests/unit_a.rs","tests/unit_b.rs"]}}],"forgotten":[{{"file":"extra.rs"}}],"blast_radius":["extra.rs"]}})
"#,
        for_args_log = for_args_log.to_string_lossy().into_owned(),
    )
}

fn fake_mcp_edit_and_graph_handlers(work_dir: &Path) -> String {
    format!(
        r#"        elif name == "edit_check":
            txt = json.dumps({{"status":"ok","symbol":args.get("symbol",""),"callers":1,"preview":bool("new_body" in args)}})
        elif name in ("replace_symbol_body", "insert_before_symbol", "insert_after_symbol"):
            if "post_check" in args and args["post_check"] != "false":
                print(json.dumps({{"jsonrpc":"2.0","id":rid,"error":{{"code":-32602,"message":"invalid value for field: post_check"}}}}), flush=True)
                continue
            sym = args.get("symbol", "")
            target = os.path.join({work_dir_str:?}, args.get("file", "server.rs"))
            with open(target, "r") as tf:
                src_text = tf.read()
            if name == "replace_symbol_body":
                updated = src_text + "\n// replaced:" + sym + "\n"
            elif name == "insert_before_symbol":
                updated = "// before:" + sym + "\n" + src_text
            else:
                updated = src_text + "\n// after:" + sym + "\n"
            with open(target, "w") as tf:
                tf.write(updated)
            if sym == "ContractBreak":
                txt = json.dumps({{"applied":name,"symbol":sym,"file":"server.rs","lines":{{"start":1,"end":3}},"edit_check":{{"status":"contract-change","incompatible":2,"sites":["extra.rs:2"]}},"tests_to_run":[{{"p":"tests/api_test.rs"}}]}})
            else:
                txt = json.dumps({{"applied":name,"symbol":sym,"file":args.get("file","server.rs"),"lines":{{"start":1,"end":3}},"edit_check":{{"status":"unchanged","incompatible":0}},"tests_to_run":[{{"p":"tests/api_test.rs"}}]}})
        elif name == "find_symbol":
            sym = args.get("symbol", "")
            if sym == "HttpServer":
                txt = json.dumps({{"symbol":{{"name":"HttpServer","kind":"cls","file":"server.rs","line":2,"handle":"sym#1234"}},"calledBy":[],"calls":[]}})
            elif sym == "DefsListTarget":
                txt = json.dumps({{"defs":[{{"name":"DefsListTarget","kind":"fn","file":"extra.rs","line":1,"handle":"sym#9999"}}]}})
            else:
                txt = json.dumps({{"symbol":{{"name":"internal_worker","kind":"fn","file":"server.rs","line":8,"handle":"sym#5678"}},"calledBy":[{{"name":"caller_fn"}}],"calls":[]}})
        elif name == "fetch_body":
            txt = json.dumps({{"name":"internal_worker","kind":"fn","file":"server.rs","line":8,"start_line":1,"end_line":3,"body":"fn internal_worker() {{\n    // helper comment\n    println!(\"work\");\n}}"}})
        elif name == "impact":
            txt = '<impact><s t="fn" n="caller_fn" p="extra.rs:1" d="1"/></impact>'
        elif name == "uses":
            txt = '<uses><about count="0"/></uses>'
        elif name == "grep":
            txt = json.dumps({{"hits":[{{"file":"server.rs","line":5,"in":"start","text":"println!(\"listening\");"}}]}})
        elif name == "connect":
            txt = '<connect><t n="caller_fn"/><t n="internal_worker"/></connect>'
        elif name == "affected":
            txt = '<affected changed="server.rs"><test p="tests/api_test.rs"/></affected>'
        elif name == "from_trace":
            txt = '<ctx task="trace"><sigs><d l="8" n="internal_worker" p="server.rs"/></sigs></ctx>'
        elif name == "batch":
            txt = '<batch><q i="0" verb="find_symbol" ok="1">HttpServer</q><q i="1" verb="impact" ok="1">caller_fn</q></batch>'
        else:
            txt = f"ok:{{name}}"
        print(json.dumps({{"jsonrpc":"2.0","id":rid,"result":{{"content":[{{"type":"text","text":txt}}],"isError":False}}}}), flush=True)
"#,
        work_dir_str = work_dir.to_string_lossy().into_owned(),
    )
}
