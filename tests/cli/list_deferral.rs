use super::{ids, Sandbox};

#[test]
fn open_deferral_dates_are_selected_before_paging() {
    let sb = Sandbox::new("list-deferral");
    // Both exclusions sort ahead of the first match.
    sb.ok(&["create", "a undated"]);
    let deferred = sb.json(&["create", "b deferred", "--defer", "2099-01-01"]);
    let dated = |title: &str, date: &str| {
        let task = sb.json(&["create", title]);
        let id = task["id"].as_str().unwrap().to_owned();
        sb.ok(&["update", &id, "--defer", date]);
        id
    };
    let past = dated("c past", "2000-01-01");
    let future = dated("d future", "2099-01-01");

    let page = |limit: &str, offset: &str| {
        sb.json(&[
            "list",
            "--status",
            "open",
            "--defer-until-present",
            "--sort",
            "title",
            "--limit",
            limit,
            "--offset",
            offset,
        ])
    };
    let first = page("1", "0");
    assert_eq!(ids(&first), [past.as_str()]);
    assert_eq!(first["total"], 2);
    assert_eq!(first["has_more"], true);

    let last = page("1", "1");
    assert_eq!(ids(&last), [future.as_str()]);
    assert_eq!(last["total"], 2);
    assert_eq!(last["has_more"], false);

    let all = page("0", "0");
    assert_eq!(ids(&all), [past, future]);
    assert_eq!(all["total"], 2);
    assert_eq!(all["has_more"], false);

    let separate = sb.json(&["list", "--status", "deferred"]);
    assert_eq!(ids(&separate), [deferred["id"].as_str().unwrap()]);
    assert_eq!(separate["total"], 1);
    assert_eq!(separate["has_more"], false);
}
