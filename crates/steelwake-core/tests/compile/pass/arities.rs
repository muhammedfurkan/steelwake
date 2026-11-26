use steelwake_core::prelude::*;
use serde::Deserialize;

#[derive(Deserialize)]
struct Input { name: String }
#[derive(Deserialize)]
struct Page { limit: Option<u32> }
struct Db;

async fn a0() -> &'static str { "" }
async fn a1(_c: Context) -> Result<Response> { Ok(Response::text("")) }
async fn a2(_p: Path<u64>, _b: Body<Input>) -> StatusCode { StatusCode::OK }
async fn a3(_s: Service<Db>, _p: Path<u64>, _q: Query<Page>) -> Result<Json<Vec<u8>>> { Ok(Json(vec![])) }
async fn a4(_h: Headers, _s: Service<Db>, _p: Path<(u64, String)>, _b: Body<Input>) -> (StatusCode, Json<u8>) { (StatusCode::CREATED, Json(1)) }
async fn a8(_1: Headers, _2: Headers, _3: Headers, _4: Headers, _5: Headers, _6: Headers, _7: Headers, _8: Context) {}

fn main() {
    let mut app = App::new();
    let _ = app.get("/a0", a0);
    let _ = app.get("/a1", a1);
    let _ = app.post("/a2/{id}", a2);
    let _ = app.get("/a3/{id}", a3);
    let _ = app.post("/a4/{id}/{n}", a4);
    let _ = app.get("/a8", a8);
    let _ = app.get("/closure", || async { "x" });
    let _ = app.get("/closure_arg", |_c: Context| async { StatusCode::OK });
}
