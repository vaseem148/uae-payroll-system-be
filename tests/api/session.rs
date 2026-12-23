use crate::support::*;
use ratib_api::config::Config;
use reqwest::{Method, StatusCode, header};
use serde_json::{Value, json};
use std::time::Duration;

/// Signs in with a client that keeps no cookies, and returns the refresh cookie as "name=value".
async fn login(w: &World, email: &str) -> (Value, String) {
    let plain = plain_client();
    let response =
        plain.post(w.url("/api/auth/login")).json(&json!({ "email": email, "password": ratib_api::demo::PASSWORD })).send().await.unwrap();
    let cookie = refresh_cookie(&response);
    let (status, body) = read(response).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    (body, cookie)
}

fn refresh_cookie(response: &reqwest::Response) -> String {
    let set =
        response.headers().get_all(header::SET_COOKIE).iter().filter_map(|v| v.to_str().ok()).find(|v| v.starts_with("ratib_refresh="));
    let set = set.expect("a refresh cookie").to_owned();
    assert!(set.contains("HttpOnly"), "{set}");
    assert!(set.contains("Path=/api/auth"), "{set}");
    set.split(';').next().unwrap().to_owned()
}

async fn refresh(w: &World, cookie: &str) -> (StatusCode, Option<String>) {
    let response = plain_client().post(w.url("/api/auth/refresh")).header(header::COOKIE, cookie).send().await.unwrap();
    let status = response.status();
    let next = (status == StatusCode::OK).then(|| refresh_cookie(&response));
    (status, next)
}

#[tokio::test]
async fn password_sign_in_gives_a_token_and_a_rotating_cookie() {
    let w = World::demo().await;
    let (body, cookie) = login(&w, AISHA).await;
    assert_eq!(body["me"]["roles"], json!(["hr", "employee"]));
    assert_eq!(body["me"]["employee"]["employee_no"], "QEF1001");
    let token = body["access_token"].as_str().unwrap();
    let me = w.http.get(w.url("/api/me")).bearer_auth(token).send().await.unwrap();
    assert_eq!(me.status(), StatusCode::OK);

    let (status, next) = refresh(&w, &cookie).await;
    assert_eq!(status, StatusCode::OK);
    let next = next.unwrap();
    assert_ne!(next, cookie, "the refresh token is exchanged");
    // Two tabs reloading at the same moment send the same cookie: the second one is not signed out.
    let (status, _) = refresh(&w, &cookie).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = refresh(&w, &next).await;
    assert_eq!(status, StatusCode::OK);
    w.end().await;
}

#[tokio::test]
async fn a_refresh_token_used_again_later_closes_the_session() {
    let config = Config { refresh_grace: Duration::from_millis(800), ..Config::for_tests() };
    let w = World::with(config, 1).await;
    let (body, cookie) = login(&w, OMAR).await;
    let (status, next) = refresh(&w, &cookie).await;
    assert_eq!(status, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    // Somebody copied the old cookie: it fails, and so does everything of that sign-in.
    let (status, _) = refresh(&w, &cookie).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = refresh(&w, &next.unwrap()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let me = w.http.get(w.url("/api/me")).bearer_auth(body["access_token"].as_str().unwrap()).send().await.unwrap();
    assert_eq!(me.status(), StatusCode::UNAUTHORIZED);
    w.end().await;
}

#[tokio::test]
async fn signing_out_ends_the_refresh_token() {
    let w = World::demo().await;
    let (_, cookie) = login(&w, PRIYA).await;
    let response = plain_client().post(w.url("/api/auth/logout")).header(header::COOKIE, &cookie).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let cleared = response.headers().get_all(header::SET_COOKIE).iter().filter_map(|v| v.to_str().ok()).any(|v| v.contains("Max-Age=0"));
    assert!(cleared, "the cookie is removed");
    let (status, _) = refresh(&w, &cookie).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    w.end().await;
}

#[tokio::test]
async fn wrong_passwords_are_limited() {
    let w = World::demo().await;
    let wrong = json!({ "email": LAYLA, "password": "not her password" });
    for _ in 0..8 {
        let (status, body) = w.call(None, Method::POST, "/api/auth/login", Some(wrong.clone())).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["code"], "wrong_password");
    }
    let (status, body) = w.call(None, Method::POST, "/api/auth/login", Some(wrong)).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    // Even the right password waits now.
    let right = json!({ "email": LAYLA, "password": ratib_api::demo::PASSWORD });
    let (status, _) = w.call(None, Method::POST, "/api/auth/login", Some(right)).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    // An account that does not exist answers like a wrong password.
    let (status, body) =
        w.call(None, Method::POST, "/api/auth/login", Some(json!({ "email": "nobody@qandeel.demo", "password": "x" }))).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::UNAUTHORIZED, Some("wrong_password")));
    w.end().await;
}

#[tokio::test]
async fn one_click_demo_sign_in_for_each_role() {
    let w = World::demo().await;
    for (role, email) in [("hr", AISHA), ("finance", OMAR), ("employee", PRIYA), ("auditor", DANIEL)] {
        let (status, body) = w.call(None, Method::POST, "/api/auth/demo", Some(json!({ "role": role }))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["me"]["email"], email);
        assert!(body["me"]["roles"].as_array().unwrap().iter().any(|r| r == role));
    }
    let (status, _) = w.call(None, Method::POST, "/api/auth/demo", Some(json!({ "role": "owner" }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    w.end().await;

    let w = World::with(Config { demo: false, ..Config::for_tests() }, 1).await;
    let (status, _) = w.call(None, Method::POST, "/api/auth/demo", Some(json!({ "role": "hr" }))).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "no demo sign-in on a real server");
    w.end().await;
}

#[tokio::test]
async fn requests_without_a_valid_token_are_refused() {
    let w = World::demo().await;
    let (status, body) = w.call(None, Method::GET, "/api/me", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "unauthorized");
    let forged = Person { id: uuid::Uuid::nil(), email: String::new(), token: "e30.e30.e30".into(), employee_id: None };
    let (status, _) = w.get(&forged, "/api/runs").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // Health and the API description are public.
    let (status, health) = w.call(None, Method::GET, "/api/health", None).await;
    assert_eq!((status, health["status"].as_str()), (StatusCode::OK, Some("ok")));
    let (status, doc) = w.call(None, Method::GET, "/api/openapi.json", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(doc["paths"]["/api/runs/{id}/approve"].is_object());
    assert_eq!(doc, serde_json::to_value(ratib_api::app::openapi()).unwrap());
    w.end().await;
}
