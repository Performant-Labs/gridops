//! "Choose first" and "Choose last" on a runner pool (#310), through `POST`,
//! `PUT` and `GET /api/v1/runner-pools` (detail and list): both default off,
//! any number of pools may share either, a pool may not have both (a 400 on
//! create, and on a `PUT` judged against the merged values, with the database
//! refusing it too), a `PUT` that leaves a field out keeps it, every change is
//! audited, and `docs/openapi/gridops-v1.json` describes both on each of
//! those operations. The token routes are in `token_access.rs`.

use super::{placement::seed_pool, *};

const BOTH: &str = "A pool can't be both Choose first and Choose last.";

/// An organization Tart pool with nothing to start, so creating it touches
/// only the database; `delta` is merged on top.
fn pool(name: &str, delta: &Value) -> Result<Value> {
    let mut body = json!({
        "installationId": 1, "name": name, "scope": "organization", "mode": "ephemeral",
        "provider": "tart", "providers": ["tart"], "labels": [],
        "image": "acme-xcode-26", "tartImage": "acme-xcode-26",
        "desiredCount": 0, "minCount": 0, "maxCount": 2, "autoscalingEnabled": false,
        "queueScaleFactor": 1, "idleTimeoutMinutes": 5, "cpuLimit": 4, "memoryLimitMb": 8192,
        "runnerGroupId": 1,
    });
    for (key, value) in delta.as_object().context("delta")? {
        body[key] = value.clone();
    }
    Ok(body)
}

async fn post(f: &Fixture, body: &Value) -> Result<(StatusCode, Value)> {
    let response = f
        .client
        .post(format!("{}/api/v1/runner-pools", f.origin))
        .header(header::COOKIE, &f.cookie)
        .header(header::ORIGIN, &f.origin)
        .json(body)
        .send()
        .await?;
    Ok((response.status(), response.json().await?))
}

pub(super) async fn put(f: &Fixture, id: &str, body: &Value) -> Result<(StatusCode, Value)> {
    let response = f
        .client
        .put(format!("{}/api/v1/runner-pools/{id}", f.origin))
        .header(header::COOKIE, &f.cookie)
        .header(header::ORIGIN, &f.origin)
        .json(body)
        .send()
        .await?;
    Ok((response.status(), response.json().await?))
}

pub(super) async fn create(f: &Fixture, name: &str, delta: &Value) -> Result<String> {
    let (status, answer) = post(f, &pool(name, delta)?).await?;
    assert_eq!(status, StatusCode::CREATED, "{name}: {answer}");
    Ok(answer["id"].as_str().context("pool id")?.to_owned())
}

pub(super) async fn read(f: &Fixture, id: &str) -> Result<Value> {
    let response = f
        .client
        .get(format!("{}/api/v1/runner-pools/{id}", f.origin))
        .header(header::COOKIE, &f.cookie)
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    Ok(response.json().await?)
}

/// `(chooseFirst, chooseLast)` as `GET` returns them.
async fn choice(f: &Fixture, id: &str) -> Result<(Value, Value)> {
    let detail = read(f, id).await?;
    Ok((detail["chooseFirst"].clone(), detail["chooseLast"].clone()))
}

/// `(chooseFirst, chooseLast)` of the pool as the list `GET` returns them.
async fn listed_choice(f: &Fixture, id: &str) -> Result<(Value, Value)> {
    let response = f
        .client
        .get(format!("{}/api/v1/runner-pools", f.origin))
        .header(header::COOKIE, &f.cookie)
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let listed: Value = response.json().await?;
    let item = listed["items"]
        .as_array()
        .context("items")?
        .iter()
        .find(|item| item["id"] == id)
        .with_context(|| format!("{id} is not listed: {listed}"))?;
    Ok((item["chooseFirst"].clone(), item["chooseLast"].clone()))
}

/// The metadata of the pool's audit events with `action`, oldest first.
pub(super) async fn audited(f: &Fixture, id: &str, action: &str) -> Result<Vec<Value>> {
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT metadata FROM audit_events WHERE action=? AND target_id=? ORDER BY created_at,rowid",
    )
    .bind(action)
    .bind(id)
    .fetch_all(&f.database)
    .await?;
    rows.iter()
        .map(|row| Ok(serde_json::from_str(row)?))
        .collect()
}

/// The edit body a client builds by reading the pool and sending it back,
/// without either choice field, with `delta` on top.
pub(super) fn edit_of(read: &Value, delta: &Value) -> Result<Value> {
    let mut body = json!({});
    for key in [
        "name",
        "mode",
        "provider",
        "providers",
        "image",
        "dockerImage",
        "tartImage",
        "macosRuntime",
        "desiredCount",
        "minCount",
        "maxCount",
        "autoscalingEnabled",
        "queueScaleFactor",
        "idleTimeoutMinutes",
        "cpuLimit",
        "memoryLimitMb",
        "runnerGroupId",
    ] {
        body[key] = read[key].clone();
    }
    // The pool-name label is added by the server; sending it back is refused.
    body["labels"] = json!([]);
    for (key, value) in delta.as_object().context("delta")? {
        body[key] = value.clone();
    }
    Ok(body)
}

#[tokio::test]
async fn a_new_pool_stores_its_choice_returns_it_and_audits_it_but_never_both() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;

    // Left out, both are off; several pools may share either choice. The
    // detail and the list both return what was stored.
    let unmarked = create(&f, "unmarked", &json!({})).await?;
    let first = create(&f, "first-a", &json!({"chooseFirst": true})).await?;
    let first_too = create(&f, "first-b", &json!({"chooseFirst": true})).await?;
    let last = create(&f, "last-a", &json!({"chooseLast": true})).await?;
    let last_too = create(
        &f,
        "last-b",
        &json!({"chooseLast": true, "chooseFirst": false}),
    )
    .await?;
    for (id, expected) in [
        (&unmarked, (json!(false), json!(false))),
        (&first, (json!(true), json!(false))),
        (&first_too, (json!(true), json!(false))),
        (&last, (json!(false), json!(true))),
        (&last_too, (json!(false), json!(true))),
    ] {
        assert_eq!(choice(&f, id).await?, expected, "detail of {id}");
        assert_eq!(listed_choice(&f, id).await?, expected, "list item {id}");
    }
    let created = audited(&f, &first, "runner_pool.created").await?;
    assert_eq!(created.len(), 1);
    assert_eq!(
        (&created[0]["chooseFirst"], &created[0]["chooseLast"]),
        (&json!(true), &json!(false)),
        "{}",
        created[0]
    );

    // Both on is refused, and nothing is stored.
    let pools =
        || sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM runner_pools").fetch_one(&f.database);
    let before = pools().await?;
    let (status, answer) = post(
        &f,
        &pool("both", &json!({"chooseFirst": true, "chooseLast": true}))?,
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(answer, json!({ "error": BOTH }));
    assert_eq!(pools().await?, before, "no refused pool was stored");

    // The database refuses it too.
    let both_in_database =
        sqlx::query("UPDATE runner_pools SET choose_first=1,choose_last=1 WHERE id=?")
            .bind(&first)
            .execute(&f.database)
            .await;
    assert!(
        both_in_database.is_err(),
        "the CHECK constraint refuses both"
    );
    assert_eq!(choice(&f, &first).await?, (json!(true), json!(false)));
    Ok(())
}

#[tokio::test]
async fn an_edit_keeps_a_choice_it_leaves_out_and_refuses_both_after_merging() -> Result<()> {
    let f = Fixture::new().await?;
    seed_pool(&f).await?;
    let id = create(&f, "linux-host-i", &json!({"chooseFirst": true})).await?;
    let detail = read(&f, &id).await?;
    let version = detail["configurationVersion"].clone();

    // A token client that has never heard of the fields keeps the choice,
    // and the audit records the values the pool resolved to.
    let (status, answer) = put(&f, &id, &edit_of(&detail, &json!({}))?).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(choice(&f, &id).await?, (json!(true), json!(false)));
    let updates = audited(&f, &id, "runner_pool.updated").await?;
    let latest = updates.last().context("an update was audited")?;
    assert_eq!(
        (&latest["chooseFirst"], &latest["chooseLast"]),
        (&json!(true), &json!(false)),
        "{latest}"
    );

    // Stored first plus a body turning last on is both: refused, unchanged.
    for (what, delta) in [
        ("merged", json!({"chooseLast": true})),
        ("sent", json!({"chooseFirst": true, "chooseLast": true})),
    ] {
        let (status, answer) = put(&f, &id, &edit_of(&detail, &delta)?).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{what}: {answer}");
        assert_eq!(answer, json!({ "error": BOTH }), "{what}");
        assert_eq!(
            choice(&f, &id).await?,
            (json!(true), json!(false)),
            "{what}"
        );
    }

    // Switching from first to last is accepted, audited, and does not
    // replace the pool's runners: the choice changes no registration.
    let (status, answer) = put(
        &f,
        &id,
        &edit_of(&detail, &json!({"chooseFirst": false, "chooseLast": true}))?,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["rollingReplacement"], false, "{answer}");
    assert_eq!(answer["configurationVersion"], version, "{answer}");
    assert_eq!(choice(&f, &id).await?, (json!(false), json!(true)));
    let updates = audited(&f, &id, "runner_pool.updated").await?;
    let latest = updates.last().context("an update was audited")?;
    assert_eq!(
        (&latest["chooseFirst"], &latest["chooseLast"]),
        (&json!(false), &json!(true)),
        "{latest}"
    );

    // And back to neither.
    let (status, answer) = put(&f, &id, &edit_of(&detail, &json!({"chooseLast": false}))?).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(choice(&f, &id).await?, (json!(false), json!(false)));
    Ok(())
}

/// #310 API surface 7: the spec describes both fields on every runner-pool
/// operation that returns or takes them (each operation with the schemas it
/// refers to).
#[test]
fn the_openapi_spec_describes_both_choices_on_every_pool_operation() -> Result<()> {
    fn inline(spec: &Value, value: &Value, depth: usize) -> Value {
        match value {
            Value::Object(object) => {
                if let Some(target) = object.get("$ref").and_then(Value::as_str)
                    && depth < 8
                {
                    let mut cursor = spec;
                    for segment in target.trim_start_matches("#/").split('/') {
                        cursor = &cursor[segment];
                    }
                    return inline(spec, cursor, depth + 1);
                }
                Value::Object(
                    object
                        .iter()
                        .map(|(key, value)| (key.clone(), inline(spec, value, depth)))
                        .collect(),
                )
            }
            Value::Array(items) => Value::Array(
                items
                    .iter()
                    .map(|value| inline(spec, value, depth))
                    .collect(),
            ),
            other => other.clone(),
        }
    }
    let spec: Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/openapi/gridops-v1.json"
    )))?;
    for (path, method) in [
        ("/api/v1/runner-pools", "get"),
        ("/api/v1/runner-pools", "post"),
        ("/api/v1/runner-pools/{pool_id}", "get"),
        ("/api/v1/runner-pools/{pool_id}", "put"),
    ] {
        let operation = &spec["paths"][path][method];
        assert!(operation.is_object(), "the spec has no {method} {path}");
        let described = inline(&spec, operation, 0).to_string();
        for field in ["chooseFirst", "chooseLast"] {
            assert!(
                described.contains(field),
                "{method} {path} does not describe {field}"
            );
        }
        // The semantics, not only the names: the default, the refusal of
        // both (word for word on the writes), and that a PUT keeps what it
        // leaves out.
        assert!(
            described.contains("`false`"),
            "{method} {path} does not say the choices default to false"
        );
        if method != "get" {
            assert!(
                described.contains(BOTH),
                "{method} {path} does not give the both-true 400 message"
            );
        }
        if method == "put" {
            assert!(
                described.contains("a field left out keeps the pool's stored value"),
                "{method} {path} does not say an omitted choice keeps its stored value"
            );
        }
    }
    Ok(())
}
