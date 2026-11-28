//! Live OSC messages: every packet VRChat sends to this service (avatar parameters, avatar
//! changes, the user camera) is published to websocket subscribers as it arrives.

use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use serde::Serialize;
use serde_json::Value;
use tokio::sync::broadcast;
use vrchat_osc::{
    models::{OscNode, OscValue},
    rosc::{OscPacket, OscType},
};

/// Avatar parameters can change every frame (velocities, viseme, voice), so the buffer is large.
const LIVE_BUFFER_CAPACITY: usize = 8192;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LiveMessage {
    /// Unix time in milliseconds when this service received the message.
    pub t: u64,
    pub address: String,
    /// The single argument, or an array when the message has several (or none: `null`).
    pub value: Value,
}

pub struct LiveState {
    messages: broadcast::Sender<Arc<LiveMessage>>,
}

impl LiveState {
    pub fn new() -> Self {
        let (messages, _) = broadcast::channel(LIVE_BUFFER_CAPACITY);
        Self { messages }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<LiveMessage>> {
        self.messages.subscribe()
    }

    /// Publishes every message in a packet (bundles are flattened).
    pub fn publish_packet(&self, packet: &OscPacket) {
        if self.messages.receiver_count() == 0 {
            return;
        }
        let t = unix_ms();
        self.publish_inner(packet, t);
    }

    fn publish_inner(&self, packet: &OscPacket, t: u64) {
        match packet {
            OscPacket::Message(message) => {
                let _ = self.messages.send(Arc::new(LiveMessage {
                    t,
                    address: message.addr.clone(),
                    value: arguments_value(&message.args),
                }));
            }
            OscPacket::Bundle(bundle) => {
                for packet in &bundle.content {
                    self.publish_inner(packet, t);
                }
            }
        }
    }
}

pub fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or_default()
}

fn arguments_value(arguments: &[OscType]) -> Value {
    match arguments {
        [] => Value::Null,
        [argument] => argument_value(argument),
        _ => Value::Array(arguments.iter().map(argument_value).collect()),
    }
}

fn argument_value(argument: &OscType) -> Value {
    match argument {
        OscType::Int(value) => Value::from(*value),
        OscType::Long(value) => Value::from(*value),
        OscType::Float(value) => finite(f64::from(*value)),
        OscType::Double(value) => finite(*value),
        OscType::Bool(value) => Value::Bool(*value),
        OscType::String(value) => Value::String(value.clone()),
        OscType::Char(value) => Value::String(value.to_string()),
        OscType::Array(array) => Value::Array(array.content.iter().map(argument_value).collect()),
        _ => Value::Null,
    }
}

fn finite(value: f64) -> Value {
    serde_json::Number::from_f64(value).map_or(Value::Null, Value::Number)
}

/// Every address under `node` that has a current value, with that value (as in `LiveMessage`).
pub fn flatten_values(node: &OscNode, values: &mut BTreeMap<String, Value>) {
    if let Some(node_values) = &node.value {
        let value = match node_values.as_slice() {
            [] => None,
            [value] => osc_value(value),
            _ => Some(Value::Array(
                node_values
                    .iter()
                    .map(|value| osc_value(value).unwrap_or(Value::Null))
                    .collect(),
            )),
        };
        if let Some(value) = value {
            values.insert(node.full_path.clone(), value);
        }
    }
    for child in node.contents.values() {
        flatten_values(child, values);
    }
}

fn osc_value(value: &OscValue) -> Option<Value> {
    match value {
        OscValue::Int(value) => Some(Value::from(*value)),
        OscValue::Float(value) => Some(finite(*value)),
        OscValue::String(value) => Some(Value::String(value.clone())),
        OscValue::Bool(value) => Some(Value::Bool(*value)),
        OscValue::Array(values) => Some(Value::Array(
            values
                .iter()
                .map(|value| osc_value(value).unwrap_or(Value::Null))
                .collect(),
        )),
        OscValue::Color(_) | OscValue::Empty {} | OscValue::Nil => None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vrchat_osc::rosc::{OscBundle, OscMessage, OscTime};

    use super::*;

    #[test]
    fn flattens_bundles_into_messages() {
        let live = LiveState::new();
        let mut receiver = live.subscribe();
        live.publish_packet(&OscPacket::Bundle(OscBundle {
            timetag: OscTime::from((0, 1)),
            content: vec![
                OscPacket::Message(OscMessage {
                    addr: "/avatar/parameters/Toggle".to_owned(),
                    args: vec![OscType::Bool(true)],
                }),
                OscPacket::Message(OscMessage {
                    addr: "/avatar/parameters/Slider".to_owned(),
                    args: vec![OscType::Float(0.5)],
                }),
            ],
        }));

        let first = receiver.try_recv().unwrap();
        let second = receiver.try_recv().unwrap();
        assert_eq!(first.address, "/avatar/parameters/Toggle");
        assert_eq!(first.value, json!(true));
        assert_eq!(second.value, json!(0.5));
        assert_eq!(first.t, second.t);
    }

    #[test]
    fn multiple_arguments_become_an_array() {
        assert_eq!(
            arguments_value(&[OscType::Int(1), OscType::Float(2.0)]),
            json!([1, 2.0])
        );
        assert_eq!(arguments_value(&[]), Value::Null);
    }

    #[test]
    fn flattens_parameter_tree_values() {
        let tree = OscNode {
            full_path: "/avatar".to_owned(),
            contents: [(
                "parameters".to_owned(),
                OscNode {
                    full_path: "/avatar/parameters".to_owned(),
                    contents: [(
                        "Hat".to_owned(),
                        OscNode {
                            full_path: "/avatar/parameters/Hat".to_owned(),
                            value: Some(vec![OscValue::Int(2)]),
                            ..Default::default()
                        },
                    )]
                    .into(),
                    ..Default::default()
                },
            )]
            .into(),
            ..Default::default()
        };
        let mut values = BTreeMap::new();
        flatten_values(&tree, &mut values);
        assert_eq!(values.len(), 1);
        assert_eq!(values["/avatar/parameters/Hat"], json!(2));
    }
}
