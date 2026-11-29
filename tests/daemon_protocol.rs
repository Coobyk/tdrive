use serde_json::json;
use std::io::BufReader;
use tdrive::daemon::protocol::{Frame, PROTOCOL_VERSION, Request, read_json_line, write_json_line};

#[test]
fn ndjson_wire_contract_round_trips_request_and_error() {
    let req = Request {
        id: "integration".into(),
        version: PROTOCOL_VERSION,
        command: "daemon.ping".into(),
        payload: json!({"timeout":1}),
    };
    let mut bytes = Vec::new();
    write_json_line(&mut bytes, &req).unwrap();
    write_json_line(
        &mut bytes,
        &Frame::error("integration", "not_found", "missing", None),
    )
    .unwrap();
    let mut reader = BufReader::new(bytes.as_slice());
    let got_req: Request = read_json_line(&mut reader).unwrap().unwrap();
    let got_frame: Frame = read_json_line(&mut reader).unwrap().unwrap();
    assert_eq!(got_req, req);
    assert!(!got_frame.ok);
    assert_eq!(got_frame.error.unwrap().code, "not_found");
}
