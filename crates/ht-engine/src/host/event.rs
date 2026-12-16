//! Host 事件的 wire 型別已搬到 [`ht_proto::host`]（engine 與協定共用的下層），
//! 這裡只 re-export，保持 `ht_engine::host::*` 既有的 API 路徑不變。

pub use ht_proto::host::{
    FieldClass, FocusObs, HostEvent, HostKey, KeySource, Modifiers, NamedKey, ShiftSide,
};
