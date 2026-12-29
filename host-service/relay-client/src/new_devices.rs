//! 等著核准的新裝置:訂閱、核准與拒絕。驗證碼只顯示在新裝置上,由使用者輸入、由主機核對;主機不會把它交給這裡。

use std::collections::HashSet;

use purrdr_protocol::{ClientMessage, DeviceApprovalAnswer, DeviceApprovalRequest, DeviceApprovalStatus, DeviceApprovalsSubscribe, ErrorCode, ServerMessage};

use crate::capability::Capability;
use crate::chats::printable;
use crate::error::Error;
use crate::host::{Feed, Follow, Host, Outlet};

/// 一台等著核准的新裝置的識別。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NewDeviceId(String);

/// 一台等著核准的新裝置。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct NewDevice {
    pub id: NewDeviceId,
    /// 新裝置自己說的名稱,不能當成證明;一行,已去掉控制字元。
    pub name: String,
    /// 核准之後是唯讀裝置。
    pub is_read_only: bool,
    /// UTC 的 RFC 3339。
    pub requested_at: String,
    /// 到這時還沒有核准就作廢,UTC 的 RFC 3339。
    pub expires_at: String,
}

impl NewDevice {
    fn of(wire: DeviceApprovalRequest) -> Self {
        NewDevice {
            id: NewDeviceId(wire.approval_id),
            name: printable(&wire.device_name),
            is_read_only: wire.read_only,
            requested_at: wire.requested_at,
            expires_at: wire.expires_at,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewDeviceChange {
    /// 現在等著的全部,取代之前的;之前有、這裡沒有的在斷線時已經結束,原因不知道。
    All(Vec<NewDevice>),
    Waiting(NewDevice),
    Ended {
        id: NewDeviceId,
        reason: NewDeviceEnd,
    },
}

/// 不再等的原因;這台裝置自己回答的也會收到。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum NewDeviceEnd {
    Approved,
    /// 被拒絕、新裝置自己取消,或驗證碼錯太多次。
    Denied,
    /// 過了期限。
    Expired,
    /// 較新的主機才有的原因。
    Unrecognized,
}

/// 等著核准的新裝置;放掉就停止。
pub struct NewDevices(Feed<NewDeviceChange>);

impl NewDevices {
    pub(crate) fn start(host: Host) -> Self {
        NewDevices(Feed::start(host, Watch))
    }

    /// 下一個變化:先是現在等著的全部,重新同步之後也會再給一次全部;同一台只會有一次 [`NewDeviceChange::Waiting`] 與一次 [`NewDeviceChange::Ended`]。
    /// 錯誤表示暫時收不到、仍在重試;`None` 是連線不在了。可以取消。
    pub async fn next(&mut self) -> Option<Result<NewDeviceChange, Error>> {
        self.0.next().await
    }
}

struct Watch;

impl Follow for Watch {
    type Update = NewDeviceChange;

    async fn follow(&mut self, host: &Host, outlet: &mut Outlet<NewDeviceChange>) -> Result<(), Error> {
        host.may_write()?;
        host.require(Capability::NewDevices)?;
        let subscribe = |request_id, stream_id| ClientMessage::DeviceApprovalsSubscribe(DeviceApprovalsSubscribe { request_id, stream_id });
        let (pending, mut pushes) = match host.open(subscribe, |_, _| None::<ClientMessage>).await? {
            (ServerMessage::DeviceApprovalsSubscribeResult(result), pushes) => (result.pending, pushes),
            (ServerMessage::ErrorMessage(error), _) => return Err(Error::of_host(&error)),
            _ => return Err(Error::ConnectionFailed),
        };
        let waiting: Vec<NewDevice> = pending.into_iter().map(NewDevice::of).collect();
        let mut told: HashSet<NewDeviceId> = waiting.iter().map(|device| device.id.clone()).collect();
        let mut ended: HashSet<NewDeviceId> = HashSet::new();
        outlet.publish(NewDeviceChange::All(waiting)).await;
        while let Some(push) = pushes.next().await {
            match push {
                ServerMessage::DeviceApprovalOpened(opened) => {
                    let device = NewDevice::of(opened.approval);
                    if told.insert(device.id.clone()) {
                        outlet.publish(NewDeviceChange::Waiting(device)).await;
                    }
                }
                ServerMessage::DeviceApprovalClosed(closed) => {
                    let reason = match closed.outcome {
                        DeviceApprovalStatus::Approved => NewDeviceEnd::Approved,
                        DeviceApprovalStatus::Denied => NewDeviceEnd::Denied,
                        DeviceApprovalStatus::Expired => NewDeviceEnd::Expired,
                        DeviceApprovalStatus::Pending | DeviceApprovalStatus::Unrecognized => NewDeviceEnd::Unrecognized,
                    };
                    let id = NewDeviceId(closed.approval_id);
                    if ended.insert(id.clone()) {
                        outlet.publish(NewDeviceChange::Ended { id, reason }).await;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}

/// 回答的結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum NewDeviceAnswer {
    /// 照回答的核准或拒絕了。
    Done,
    /// 驗證碼不符,新裝置仍在等,可以再試。
    WrongCode,
    /// 這次驗證碼不符,而且錯滿五次,新裝置要重新配對。較舊的主機只說 [`NewDeviceAnswer::Ended`]。
    TooManyWrongCodes,
    /// 已經不再等了,這次沒有生效;原因從 [`NewDevices`] 來。
    Ended,
}

/// `code` 是空的就是拒絕。
pub(crate) async fn answer(host: &Host, id: &NewDeviceId, code: Option<&str>) -> Result<NewDeviceAnswer, Error> {
    host.may_write()?;
    host.require(Capability::NewDevices)?;
    let ask = |request_id| {
        ClientMessage::DeviceApprovalAnswer(DeviceApprovalAnswer {
            request_id,
            approval_id: id.0.clone(),
            approve: code.is_some(),
            verification_code: code.map(|code| code.trim().to_owned()),
        })
    };
    match host.request(ask).await? {
        ServerMessage::DeviceApprovalAnswerResult(_) => Ok(NewDeviceAnswer::Done),
        ServerMessage::ErrorMessage(error) => match error.code {
            ErrorCode::DeviceApprovalCodeMismatch => Ok(NewDeviceAnswer::WrongCode),
            ErrorCode::DeviceApprovalClosed if error.code_attempts_exceeded == Some(true) => Ok(NewDeviceAnswer::TooManyWrongCodes),
            ErrorCode::DeviceApprovalClosed => Ok(NewDeviceAnswer::Ended),
            _ => Err(Error::of_change(&error, Error::reason)),
        },
        _ => Err(Error::OutcomeUnknown),
    }
}
