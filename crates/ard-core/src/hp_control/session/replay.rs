// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! Trace format shared with qa/native/hp_control/session.mjs. Uses the JS
//! oracle's virtual time. Real key material never enters a trace.
use super::*;
use crate::hp_control::negotiation::test_answer;

pub(crate) struct Replay {
    name: String,
    session: HpSession,
    states: Vec<String>,
    changes: Vec<&'static str>,
    offers: u64,
    current: u64,
}

fn label(s: State) -> &'static str {
    match s {
        State::Idle => "idle",
        State::Offering => "offering",
        State::Waiting => "waiting",
        State::Streaming => "streaming",
        State::Closed => "closed",
        State::Failed(_) => "failed",
    }
}

impl Replay {
    pub(crate) fn new(fields: &[&str]) -> Self {
        let config = Config {
            codec: if fields[2] == "h264" {
                VideoCodec::H264
            } else {
                VideoCodec::Hevc
            },
            requested_stripes: fields[3].parse().unwrap(),
            allow_stripe_fallback: fields[4] == "true",
            auto_hevc_fallback: fields[5] == "true",
            allow_alternate_presenter: true,
            ..Config::default()
        };
        Self {
            name: fields[1].into(),
            session: HpSession::new(config, 0),
            states: Vec::new(),
            changes: Vec::new(),
            offers: 0,
            current: 0,
        }
    }

    pub(crate) fn step(&mut self, v: &[&str]) {
        let now = v[2].parse().unwrap();
        let mut hello = [0; 18];
        hello[1] = 16;
        let mut ports = [0; 38];
        ports[1] = 36;
        ports[3] = 1;
        ports[10..12].copy_from_slice(&5900u16.to_be_bytes());
        ports[16..18].copy_from_slice(&5901u16.to_be_bytes());
        let response;
        let event = match v[1] {
            "open" => Input::MediaReady,
            "encrypt" => Input::Encrypted,
            "hello" => Input::Message1(&hello),
            "badhello" => Input::Message1(&[0]),
            "ports" => Input::Answer(&ports),
            "answer1" | "answer4" => {
                response = test_answer(Some(if v[1] == "answer1" { 1 } else { 4 }));
                Input::Answer(&response)
            }
            "badanswer" => Input::Answer(&[0]),
            "present" => Input::Presented(self.current),
            "close" => Input::Close,
            "grace" => Input::CanWaitForVirtual(true),
            "resize" => Input::Reoffer,
            "hide" | "show" => Input::Visible(v[1] == "show"),
            "hold" => Input::Hold,
            "restart" => Input::Restart,
            event if event.starts_with('+') => Input::Tick,
            reason => Input::Fault {
                generation: self.current,
                reason: match reason {
                    "gap" => Failure::AssemblyGap,
                    "stalled" => Failure::Stalled,
                    "gpu-pressure" => Failure::GpuPressure,
                    "decoder" => Failure::Decoder,
                    "presentation" => Failure::Presentation,
                    _ => panic!("unsupported reason {reason}"),
                },
            },
        };
        for action in self.session.handle(event, now) {
            match action {
                Action::Offer { .. } => self.offers += 1,
                Action::Activate(stream) => self.current = stream.generation,
                Action::State(State::Failed(why)) => {
                    self.states.push(format!("failed-{}", why.code()))
                }
                Action::State(state) => self.states.push(label(state).to_owned()),
                Action::Resize { active, presented } => self.changes.push(if active {
                    "begin"
                } else if presented {
                    "shown"
                } else {
                    "cancel"
                }),
                _ => (),
            }
        }
        let actual = [
            label(self.session.state()).to_owned(),
            self.states.join(","),
            self.changes.join(","),
            self.offers.to_string(),
            self.session.requested_stripes().to_string(),
            if self.session.codec() == VideoCodec::H264 {
                "h264"
            } else {
                "hevc"
            }
            .to_owned(),
            self.session.reoffering().to_string(),
            self.session.stats().message1_grace.to_string(),
        ];
        assert_eq!(
            &actual[..],
            &v[3..],
            "scenario {} op {} at {now}",
            self.name,
            v[1]
        );
    }
}
