//! A list of changes, approved at once: what a bot may propose, what an answer ticks, and what the
//! host carries out.

use super::*;

/// The proposal of a list of `inputs` on option A.
fn list(inputs: &[Value]) -> Value {
    json!({ "question": "Book these?",
            "options": [{ "label": "Yes" }, { "label": "No" }],
            "proposal": { "option": "A", "action": "books.draft-booking", "inputs": inputs } })
}

fn invoices(count: usize) -> Vec<Value> {
    (1..=count).map(|number| invoice(&format!("N-{number}"))).collect()
}

impl Host {
    /// The proposal on show.
    async fn shown(&self) -> Value {
        let shown = self.state.db.read(|conn| {
            let ask = conn.query_row("SELECT MAX(id) FROM asks", [], |r| r.get(0))?;
            crate::proposals::of_ask(conn, ask)
        });
        shown.await.unwrap().unwrap()
    }

    /// Approves the items `ticked` of the list on show, as the answer to its ask does.
    async fn approves(&self, ticked: &'static [usize]) {
        let approved = self.state.db.write(move |tx| {
            let ask: i64 = tx.query_row("SELECT MAX(id) FROM asks", [], |r| r.get(0))?;
            let open = crate::proposals::on_option(tx, ask, "A")?.unwrap();
            let body = crate::proposals::body(tx, open.id)?;
            let picked = Some((ticked, crate::proposals::items_in(&body).unwrap()));
            crate::proposals::approve_items(tx, &open, picked, "codescope", "codescope:d_1", 1)?;
            let case = tx.query_row("SELECT case_id FROM asks WHERE id = ?1", [ask], |r| r.get(0))?;
            for run in crate::proposals::runs_of(&body, ticked) {
                let list = Some(open.id);
                crate::runs::queue(tx, case, "sentinel", None, list, &run, "api", false, 1)?;
            }
            Ok(())
        });
        approved.await.unwrap();
    }

    /// Carries out the next queued run; `false` when there is none.
    async fn runs_next(&self) -> bool {
        let taken = self.state.db.write(|tx| crate::runs::take(tx, None, 2)).await.unwrap();
        let Some(started) = taken else { return false };
        self.run(started).await;
        true
    }

    /// How each run ended, in order.
    async fn ends(&self) -> Vec<String> {
        let ends = self.state.db.read(|conn| {
            let mut stmt = conn.prepare("SELECT status FROM runs ORDER BY id")?;
            Ok(stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?)
        });
        ends.await.unwrap()
    }

    /// What the bot was told of lists, and how many events of runs it got.
    async fn told(&self) -> (Vec<Value>, usize) {
        let told = self.state.db.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT kind, data FROM events WHERE connector = 'host'
                 AND kind IN ('list.finished', 'action.finished') ORDER BY id",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<Vec<(String, String)>>>()?)
        });
        let (lists, runs): (Vec<_>, Vec<_>) =
            told.await.unwrap().into_iter().partition(|(kind, _)| kind == "list.finished");
        (lists.iter().map(|(_, data)| serde_json::from_str(data).unwrap()).collect(), runs.len())
    }
}

#[tokio::test]
async fn a_list_shows_each_request_and_carries_out_those_that_are_ticked() {
    let host = Host::new().await;
    let asked = host.call("propose", list(&invoices(3))).await;
    let said = "books.draft-booking, a list of 3";
    assert!(!asked.is_error && asked.text.contains(said), "{asked:?}");
    let shown = host.shown().await;
    assert_eq!(shown["items"].as_array().unwrap().len(), 3);
    assert_eq!(shown["items"][1]["request"]["body"]["reference"], "Invoice N-2");
    assert!(shown.get("input").is_none() && shown.get("argv").is_none());

    host.approves(&[1, 3]).await;
    assert!(host.runs_next().await);
    assert_eq!(host.told().await, (vec![], 0), "it is told once, at the end");
    assert!(host.runs_next().await && !host.runs_next().await);
    let sent: Vec<String> = host.service.heard().into_iter().map(|(_, body)| body).collect();
    assert_eq!(sent.len(), 2);
    assert!(sent[0].contains("Invoice N-1") && sent[1].contains("Invoice N-3"), "{sent:?}");

    let (told, runs) = host.told().await;
    assert_eq!((told.len(), runs), (1, 0));
    assert_eq!((&told[0]["approved"], &told[0]["done"]), (&json!(2), &json!(2)));
    assert_eq!(told[0]["items"][1]["item"], 3);
    assert!(told[0]["items"][1]["input"].as_str().unwrap().contains("number: N-3"));
    // On the case: what came of each, and no word of it waiting or running.
    let on_case = "SELECT count(*) FROM timeline WHERE kind = 'action'
                   AND json_extract(data, '$.status') = 'done' AND json_extract(data, '$.of') = 3";
    assert_eq!(host.count(on_case).await, 2);
    assert_eq!(host.count("SELECT count(*) FROM timeline WHERE kind = 'action'").await, 2);
}

#[tokio::test]
async fn after_an_unknown_outcome_the_rest_of_a_list_stays() {
    let host = Host::new().await;
    host.call("propose", list(&invoices(4))).await;
    host.approves(&[1, 2, 3, 4]).await;
    assert!(host.runs_next().await);
    host.service.answers(502, "bad gateway");
    assert!(host.runs_next().await);
    assert!(!host.runs_next().await);
    assert_eq!(host.ends().await, ["done", "unknown", "stale", "stale"]);
    assert_eq!(host.service.heard().len(), 2);
    let (told, _) = host.told().await;
    assert_eq!((told.len(), &told[0]["done"]), (1, &json!(1)));
    let why = told[0]["items"][3]["came"].as_str().unwrap();
    assert!(why.contains("whether r_2, before it on the list, was done is unknown"), "{why}");
    let open = "SELECT count(*) FROM asks WHERE status = 'open' AND question LIKE 'Whether %'";
    assert_eq!(host.count(open).await, 1);
}

#[tokio::test]
async fn a_restart_in_the_middle_of_a_list_stops_it_and_one_at_its_end_tells_the_bot() {
    for (ticked, ends) in [(&[1, 2][..], &["unknown", "stale"][..]), (&[2], &["unknown"])] {
        let host = Host::new().await;
        host.call("propose", list(&invoices(2))).await;
        host.approves(ticked).await;
        host.state.db.write(|tx| crate::runs::take(tx, None, 2)).await.unwrap().unwrap();
        host.state.db.write(|tx| crate::runs::recover(tx, 3)).await.unwrap();
        assert_eq!(host.ends().await, ends);
        assert_eq!(host.told().await.0.len(), 1);
        assert!(!host.runs_next().await);
    }
}

#[tokio::test]
async fn a_list_waits_while_one_of_it_has_no_outcome_on_record() {
    let host = Host::new().await;
    host.call("propose", list(&invoices(2))).await;
    host.approves(&[1, 2]).await;
    let take = async || host.state.db.write(|tx| crate::runs::take(tx, None, 2)).await.unwrap();
    assert!(take().await.is_some() && take().await.is_none());
}

#[tokio::test]
async fn the_bot_hears_of_every_item_of_a_long_list() {
    let host = Host::new().await;
    let inputs: Vec<Value> =
        (10..30).map(|n| invoice(&format!("{n}{}", "票".repeat(190)))).collect();
    let asked = host.call("propose", list(&inputs)).await;
    assert!(!asked.is_error, "{asked:?}");
    host.approves(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20]).await;
    for _ in 0..20 {
        host.service.answers(201, &"済".repeat(1000));
    }
    while host.runs_next().await {}
    let (told, _) = host.told().await;
    assert_eq!(told[0]["items"].as_array().unwrap().len(), 20);
    let size = serde_json::to_string_pretty(&told[0]).unwrap().len();
    assert!(size <= 12 * 1024, "{size}");
}

#[tokio::test]
async fn an_item_the_service_refuses_does_not_hold_up_the_rest() {
    let host = Host::new().await;
    host.call("propose", list(&invoices(2))).await;
    host.approves(&[1, 2]).await;
    let reply = format!(r#"{{"error":"no such supplier {}"}}"#, "é".repeat(5000));
    host.service.answers(422, &reply);
    host.runs_next().await;
    host.runs_next().await;
    assert_eq!(host.ends().await, ["failed", "done"]);
    let (told, _) = host.told().await;
    let came = told[0]["items"][0]["came"].as_str().unwrap();
    assert!(came.contains("no such supplier") && came.chars().count() < 250, "{came}");
}

#[tokio::test]
async fn a_list_moves_no_further_under_another_configuration() {
    let host = Host::new().await;
    host.call("propose", list(&invoices(2))).await;
    host.approves(&[1, 2]).await;
    assert!(host.runs_next().await);
    let later = host.state.db.write(|tx| crate::runs::take(tx, Some("c2"), 2)).await.unwrap();
    assert!(later.is_none());
    assert_eq!(host.ends().await, ["done", "stale"]);
    assert_eq!(host.told().await.0.len(), 1);
}

#[tokio::test]
async fn a_list_that_is_none_or_holds_one_thing_twice_is_refused() {
    let host = Host::new().await;
    assert_eq!(host.book(invoice("N-9")).await.exit_code, Some(0));
    let mut twice = invoices(2);
    twice.push(invoice(" N-1 "));
    let mut wrong = invoices(2);
    wrong[1]["amount"] = json!("a lot");
    let mut long = invoices(8);
    long.iter_mut().for_each(|one| one["note"] = json!("a".repeat(20_000)));
    for (inputs, why) in [
        (invoices(1), "2 to 20 inputs, not 1"),
        (invoices(21), "2 to 20 inputs, not 21"),
        (twice, "Items 1 and 3 are the same change"),
        (wrong, "Item 2: "),
        (long, "KB and can be 128 KB: propose it in parts"),
        (vec![invoice("N-1"), invoice("N-9")], "Item 2: books.draft-booking: r_1 made this"),
    ] {
        let said = host.call("propose", list(&inputs)).await;
        assert!(said.is_error && said.text.contains(why), "{why}: {}", said.text);
    }
    let mut both = list(&invoices(2));
    both["proposal"]["input"] = invoice("N-1");
    let mut none = list(&[]);
    none["proposal"].as_object_mut().unwrap().remove("inputs");
    for arguments in [both, none] {
        let said = host.call("propose", arguments).await;
        assert!(said.is_error && said.text.contains("not both"), "{}", said.text);
    }
    assert_eq!(host.count("SELECT count(*) FROM asks").await, 0);
}

#[tokio::test]
async fn what_cannot_be_undone_and_what_is_no_connections_is_no_list() {
    let host = Host::with(|books| {
        books["requests"]["draft-booking"]["effect"] = json!("irreversible");
    })
    .await;
    let said = host.call("propose", list(&invoices(2))).await;
    assert!(said.is_error && said.text.contains("can't be undone"), "{}", said.text);
    let other = crate::proposals::tests::restart("change");
    let why = crate::tools::may_be_listed(&other, 2).unwrap_err();
    assert!(why.contains("no change of a connected service"), "{why}");
}
