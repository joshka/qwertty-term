//! Image state and replies must match after each APC, including intermediate
//! chunks where looking only at the final terminal would hide early display.
#![cfg(feature = "reference")]

use vt_diff::{Aspect, Case, Step, compare};

#[test]
fn kitty_graphics_command_sequences() {
    let sequences: &[&[&str]] = &[
        &["a=T,f=24,s=3,v=1,t=d,i=1,m=1;AAEC", "m=1;AwQF", "m=0;BgcI"],
        &[
            "a=t,f=32,i=1,s=1,v=1,o=z;eJxjYGRiBgAADgAH",
            "a=t,f=32,i=2,s=1,v=1,o=z;eJxjYGRiBgAADgAHAA==",
        ],
        &[
            "a=q,f=32,i=10,s=1,v=1;AQIDBA==",
            "a=p,i=10",
            "a=q,i=11,s=1,v=1;AQ==",
        ],
        &[
            "a=T,i=2,p=1,s=1,v=1,c=3,r=1;AQIDBA==",
            "a=T,i=3,p=2,s=1,v=1,P=2,Q=1;AQIDBA==",
            "a=d,d=I,i=2",
            "a=p,i=3",
        ],
        &[
            "a=T,i=1,p=2,s=1,v=1,c=1,r=2;AQIDBA==",
            "a=f,i=1,s=1,v=1;BAUGBw==",
            "a=a,i=1,c=2",
            "a=d,d=f,i=1,r=1",
        ],
        &[
            "a=T,i=2,p=1,s=1,v=1,c=3,r=1;AQIDBA==",
            "a=T,i=2,p=1,s=1,v=1,c=1,r=1,m=1;AQID",
            "m=1;",
            "m=0;BA==",
        ],
        &["a=t,i=1,I=2", "a=d,i=1,I=2", "a=p,i=1,I=2", "a=f,i=1,I=2"],
        &[
            "a=T,i=1,p=1,s=1,v=1,c=4,r=4294967295;AQIDBA==",
            "a=p,i=1,c=11,r=1",
            "a=p,i=1,c=12,r=1",
        ],
    ];
    for &commands in sequences {
        let mut case = Case {
            cols: 12,
            rows: 5,
            scrollback: 100_000,
            steps: Vec::new(),
        };
        for cmd in commands {
            case.steps
                .push(Step::Feed(format!("\x1b_G{cmd}\x1b\\").into_bytes()));
            for difference in compare(&case) {
                if matches!(
                    difference.aspect,
                    Aspect::Images
                        | Aspect::Cursor
                        | Aspect::Reply
                        | Aspect::Scrollback
                        | Aspect::Panic
                ) {
                    panic!("{}\n{}", case.describe(), difference.describe());
                }
            }
        }
    }
}
