//! A file attached to a Teams message, as the web client attaches one with its paperclip: the file goes to the
//! sender's OneDrive, in "Microsoft Teams Chat Files", the chat's other members are given access to it when the message
//! is sent, and the message lists it in `properties.files`. A picture file also gets a preview in the media service,
//! which the message shows; it is still a file, not a picture in the message.
//!
//! The OneDrive is found through Graph (`/me/drive/root`, its `sharepointIds.siteUrl`), the one read that changes
//! nothing. The upload and the grant go to that site with a SharePoint token minted for its host, as the web client's
//! do. See "Sending pictures and files" in `docs/teams-web-protocol.md`.

use super::{AmsPicture, TeamsBackend, picture_size};
use crate::error::{Error, Result};
use crate::http::{self, Call, Headers, urlencode};
use crate::lock;
use crate::model::{Attachment, OutgoingFile};
use crate::shares;
use crate::text::{clean, id_tag};
use crate::unix_now as now;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;

/// The largest file this client attaches: its own limit, since it is read whole into memory and sent in one request
/// (the service takes far larger ones in pieces, which this client does not do).
pub(super) const MAX_FILE_UPLOAD: u64 = 100 * 1024 * 1024;
/// How long one file upload may take altogether.
pub(super) const UPLOAD_TIMEOUT: Duration = Duration::from_secs(600);
/// The OneDrive folder the web client puts a chat's files in.
const CHAT_FILES_FOLDER: &str = "Microsoft Teams Chat Files";
/// What [`Uploaded::reference`](crate::Uploaded::reference) starts with for a file (a picture's is `<id> <w> <h>`).
const FILE_REFERENCE: &str = "file:";
/// The most people one file is shared with: a chat larger than this is refused rather than half shared.
const MAX_RECIPIENTS: usize = 250;

/// A file in the sender's OneDrive, uploaded for a message that is not sent yet: what the message needs to list it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct DriveFile {
    /// The name OneDrive gave it (another file of that name already there makes it `name 1.ext`).
    pub(super) name: String,
    /// The drive item's id.
    item_id: String,
    /// `sharepointIds.listItemUniqueId`, what the grant and the message name it by.
    unique_id: String,
    web_url: String,
    /// The OneDrive site, `https://<tenant>-my.sharepoint.com/personal/<user>`, without a trailing slash.
    site_url: String,
    drive_id: String,
    list_id: String,
    site_id: String,
    web_id: String,
    /// The extension, lower case and without the dot (`png`); empty if it has none.
    file_type: String,
    /// The preview the media service holds for a picture file.
    preview: Option<(String, u32, u32)>,
}

/// What the grant gave back: the sharing link, and the permission's id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Share {
    url: String,
    id: String,
}

impl DriveFile {
    /// What [`Uploaded::reference`](crate::Uploaded::reference) holds.
    pub(super) fn reference(&self) -> String {
        format!(
            "{FILE_REFERENCE}{}",
            serde_json::to_string(self).unwrap_or_default()
        )
    }

    /// The file a reference names, if it is one this backend made and every address in it is still a OneDrive's.
    pub(super) fn from_reference(reference: &str) -> Option<Self> {
        let file: Self = serde_json::from_str(reference.strip_prefix(FILE_REFERENCE)?).ok()?;
        let well_formed = is_onedrive_site(&file.site_url)
            && file.web_url.starts_with(&format!("{}/", file.site_url))
            && [&file.item_id, &file.drive_id]
                .iter()
                .all(|id| is_item_id(id))
            && [&file.unique_id, &file.list_id, &file.site_id, &file.web_id]
                .iter()
                .all(|id| is_guid(id))
            && file
                .preview
                .as_ref()
                .is_none_or(|(id, _, _)| super::is_ams_id(id));
        well_formed.then_some(file)
    }

    /// The upload's answer read as a file, if it has everything a message needs and its addresses are on `site`.
    fn from_upload(v: &Value, site: &str, preview: Option<(String, u32, u32)>) -> Option<Self> {
        let text = |v: &Value| v.as_str().map(str::to_string);
        let ids = &v["sharepointIds"];
        let name = clean(v["name"].as_str()?);
        let file = Self {
            file_type: extension(&name),
            name,
            item_id: text(&v["id"])?,
            unique_id: text(&ids["listItemUniqueId"])?.to_ascii_lowercase(),
            web_url: text(&v["webUrl"])?,
            site_url: site.to_string(),
            drive_id: text(&v["parentReference"]["driveId"])?,
            list_id: text(&ids["listId"])?,
            site_id: text(&ids["siteId"])?,
            web_id: text(&ids["webId"])?,
            preview,
        };
        let same_site = text(&ids["siteUrl"])
            .is_some_and(|s| s.trim_end_matches('/').eq_ignore_ascii_case(site));
        (same_site && !file.name.is_empty())
            .then(|| file.reference())
            .and_then(|r| Self::from_reference(&r))
    }

    /// The `properties.files` entry the web client writes for this file, shared as `share` (`None` when nobody else
    /// was given it), its preview served by `view` (`regionGtms.ams`).
    pub(super) fn entry(&self, share: Option<&Share>, view: &str) -> Value {
        let base = format!("{}/", self.site_url);
        let mut entry = json!({
            "@type": "http://schema.skype.com/File",
            "version": 2,
            "id": self.unique_id,
            "itemid": self.unique_id,
            "baseUrl": base,
            "type": self.file_type,
            "fileType": self.file_type,
            "title": self.name,
            "fileName": self.name,
            "state": "active",
            "objectUrl": self.web_url,
            "providerData": "",
            "fileInfo": {
                "itemId": self.item_id,
                "fileUrl": self.web_url,
                "siteUrl": base,
                "serverRelativeUrl": "",
                "shareUrl": share.map(|s| s.url.as_str()),
                "shareId": share.map(|s| s.id.as_str()),
            },
            "botFileProperties": {},
            "permissionScope": "SpecificPeople",
            "fileChicletState": { "serviceName": "p2p", "state": "active" },
            "sharepointIds": {
                "driveId": self.drive_id,
                "listId": self.list_id,
                "listItemUniqueId": self.unique_id,
                "siteId": self.site_id,
                "siteUrl": self.site_url,
                "webId": self.web_id,
            },
            "altText": null,
            "chicletBreadcrumbs": null,
            "isUploadError": null,
            "openUrl": null,
            "progressComplete": null,
            "publication": null,
            "site": null,
        });
        // Every entry has one; a file that is not a picture has an empty one.
        entry["filePreview"] = match &self.preview {
            Some((id, width, height)) => json!({
                "previewUrl": format!("{view}/v1/objects/{id}/views/imgo"),
                "previewWidth": width,
                "previewHeight": height,
            }),
            None => json!({ "previewUrl": "", "previewWidth": 0, "previewHeight": 0 }),
        };
        entry
    }

    /// The preview's media object, for the message's `amsreferences`.
    pub(super) fn preview_id(&self) -> Option<&str> {
        self.preview.as_ref().map(|(id, _, _)| id.as_str())
    }

    /// How the sent message lists it.
    pub(super) fn attachment(&self) -> Attachment {
        Attachment {
            name: self.name.clone(),
            content_type: self.file_type.clone(),
            url: Some(self.web_url.clone()),
        }
    }
}

/// `name`'s extension, lower case, without the dot; empty if it has none.
fn extension(name: &str) -> String {
    name.rsplit_once('.')
        .map(|(stem, ext)| (stem, ext.to_ascii_lowercase()))
        .filter(|(stem, ext)| {
            !stem.is_empty()
                && !ext.is_empty()
                && ext.len() <= 16
                && ext.chars().all(|c| c.is_ascii_alphanumeric())
        })
        .map(|(_, ext)| ext)
        .unwrap_or_default()
}

/// A GUID as SharePoint writes them, in either case.
fn is_guid(id: &str) -> bool {
    id.len() == 36
        && id.char_indices().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

/// A drive or drive item id (`01ABC...`, `b!Xy-_...`): it goes into URLs and the message, so plain characters only.
fn is_item_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '!'))
}

/// Whether `url` is a OneDrive site the SharePoint token may go to: `https://<tenant>-my.sharepoint.com/personal/<one
/// segment>` and nothing more, on a host that passes [`shares::is_download_url`].
pub(super) fn is_onedrive_site(url: &str) -> bool {
    #[cfg(test)]
    if shares::is_download_url(url) && url.starts_with("http://127.0.0.1:") {
        return url.contains("/personal/");
    }
    let Ok(u) = url::Url::parse(url) else {
        return false;
    };
    let mut segments = u.path().trim_end_matches('/').split('/').skip(1);
    let personal = segments.next() == Some("personal")
        && segments.next().is_some_and(|user| {
            !user.is_empty()
                && user
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        })
        && segments.next().is_none();
    shares::is_download_url(url)
        && u.host_str().is_some_and(|h| {
            h.ends_with("-my.sharepoint.com") && h.len() > "-my.sharepoint.com".len()
        })
        && personal
        && u.query().is_none()
        && u.fragment().is_none()
}

/// What a grant's answer came to.
#[derive(Debug, PartialEq, Eq)]
enum Invite {
    /// A sharing link on the OneDrive's own host, and the permission's id.
    Link(Share),
    /// The grant was made and the answer carries no link at all: the people named can open the file at its own address.
    Granted,
    /// The answer cannot be used, for this reason (said in the log, never shown with content).
    Unusable(&'static str),
}

/// Read the grant's answer. A link must be on `site`'s host and its permission id plain; one that is not is refused,
/// never passed over for a later permission that happens to look right.
fn read_invite(v: &Value, site: &str) -> Invite {
    let Some(host) = url::Url::parse(site)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
    else {
        return Invite::Unusable("the OneDrive site has no host");
    };
    let Some(permissions) = v["value"].as_array().filter(|p| !p.is_empty()) else {
        return Invite::Unusable("the answer has no permissions");
    };
    let mut linked = false;
    for permission in permissions {
        let link = &permission["link"];
        if link.is_null() {
            continue;
        }
        linked = true;
        let Some(url) = link["webUrl"].as_str() else {
            return Invite::Unusable("a link has no address");
        };
        let Some(id) = permission["id"]
            .as_str()
            .filter(|id| is_item_id(id) || is_guid(id))
        else {
            return Invite::Unusable("a permission's id is not a plain id");
        };
        let on_site = url::Url::parse(url)
            .is_ok_and(|u| u.host_str() == Some(host.as_str()) && shares::is_download_url(url));
        if on_site {
            return Invite::Link(Share {
                url: url.to_string(),
                id: id.to_string(),
            });
        }
    }
    if linked {
        Invite::Unusable("no link is on the OneDrive's own host")
    } else {
        Invite::Granted
    }
}

impl TeamsBackend {
    /// The sender's OneDrive site, read once through Graph and kept.
    fn onedrive_site(&self) -> Result<String> {
        if let Some(site) = lock(&self.onedrive).clone() {
            return Ok(site);
        }
        let v = self.graph_request(
            "find your OneDrive",
            "GET",
            &format!(
                "{}/me/drive/root?$select=sharepointIds,webUrl",
                self.graph_base
            ),
            None,
        )?;
        let site = v["sharepointIds"]["siteUrl"]
            .as_str()
            .map(|s| s.trim_end_matches('/').to_string())
            .filter(|s| is_onedrive_site(s))
            .ok_or(Error::Unexpected {
                operation: "find your OneDrive",
                detail: "Graph named no OneDrive site this client sends files to",
            })?;
        *lock(&self.onedrive) = Some(site.clone());
        Ok(site)
    }

    /// The SharePoint token for `site`'s host; `force` discards the cached one (after a 401).
    fn sharepoint_token(&self, site: &str, force: bool) -> Result<String> {
        let host = url::Url::parse(site)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .unwrap_or_default();
        let mut cached = lock(&self.sharepoint);
        if !force
            && let Some((_, t, _)) = cached
                .as_ref()
                .filter(|(h, _, exp)| *h == host && now().saturating_add(120) < *exp)
        {
            return Ok(t.clone());
        }
        let (token, expires_in) = self.auth.sharepoint_token(&host)?;
        *cached = Some((host, token.clone(), now().saturating_add(expires_in.max(0))));
        Ok(token)
    }

    /// The headers a request to the OneDrive site takes, as the web client's: the SharePoint bearer and the browser's
    /// `User-Agent`.
    fn sharepoint_headers(&self, site: &str, renewed: bool) -> Result<Headers> {
        Ok(vec![
            (
                "Authorization",
                format!("Bearer {}", self.sharepoint_token(site, renewed)?),
            ),
            ("Accept", "application/json".to_string()),
            ("User-Agent", self.auth.user_agent()),
            ("Referer", "https://teams.microsoft.com/".to_string()),
        ])
    }

    /// Put `file` in the sender's OneDrive for a message to `chat`, with a preview in the media service if it is a
    /// picture. Nobody but the sender can open it until [`Self::share_files`].
    pub(super) fn upload_file(&self, chat: &str, file: &OutgoingFile) -> Result<DriveFile> {
        if file.bytes.len() as u64 > MAX_FILE_UPLOAD {
            return Err(Error::TooLarge {
                operation: "upload file",
                limit_bytes: MAX_FILE_UPLOAD,
            });
        }
        if is_channel(chat) {
            return Err(Error::Unsupported {
                operation: "attach a file",
                detail: "files go to chats; a channel post cannot have one yet",
            });
        }
        let name = clean(&file.name);
        if name.is_empty() || name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']) {
            return Err(Error::InvalidInput {
                what: "file name",
                value: name.chars().take(40).collect(),
            });
        }
        let site = self.onedrive_site()?;
        // A picture file gets the preview the web client gives one; without it the file still goes, as a file.
        let preview = match picture_size(&file.bytes) {
            Ok(_) => match self.upload_picture_as(chat, file, "Attached") {
                Ok(AmsPicture { id, width, height }) => Some((id, width, height)),
                Err(e) => {
                    log::warn!("no preview for a picture file: {}", e.for_log());
                    None
                }
            },
            Err(_) => None,
        };
        let url = format!(
            "{site}/_api/v2.0/drive/root:/{}/{}:/content?@name.conflictBehavior=rename&$select=id,name,webUrl,sharepointIds,parentReference",
            urlencode(CHAT_FILES_FOLDER),
            urlencode(&name)
        );
        let call = Call {
            agent: &self.uploads,
            recorder: self.recorder.as_deref(),
            operation: "upload file",
            method: "PUT",
            url: &url,
            body: None,
        };
        let answer = http::call_bytes(
            &call,
            &file.bytes,
            "application/octet-stream",
            &mut |renewed| self.sharepoint_headers(&site, renewed),
        )?;
        let uploaded =
            DriveFile::from_upload(&answer, &site, preview).ok_or(Error::Unexpected {
                operation: "upload file",
                detail: "OneDrive's answer did not say where the file is",
            })?;
        log::info!(
            "uploaded a file ({} bytes{}) as {}",
            file.bytes.len(),
            if uploaded.preview.is_some() {
                ", with a preview"
            } else {
                ""
            },
            id_tag(&uploaded.unique_id)
        );
        Ok(uploaded)
    }

    /// Give every member of `chat` but the sender access to `file`, as the web client does just before it sends: one
    /// grant naming them all. A chat of one (notes to self) needs none, and there is no share (`None`).
    pub(super) fn share_file(&self, chat: &str, file: &DriveFile) -> Result<Option<Share>> {
        let live = self.live(None)?;
        let me = self.auth.me().0;
        let mut people: Vec<String> = self
            .members_for_share(&live, chat)?
            .into_iter()
            .filter(|id| is_guid(id) && !id.eq_ignore_ascii_case(&me))
            .collect();
        people.sort_unstable();
        people.dedup();
        if people.is_empty() {
            return Ok(None);
        }
        if people.len() > MAX_RECIPIENTS {
            return Err(Error::Unsupported {
                operation: "share file",
                detail: "the chat has more people than this client shares a file with",
            });
        }
        let url = format!(
            "{}/_api/v2.0/sites/root/items/{}/driveItem/invite",
            file.site_url, file.unique_id
        );
        // SharePoint refuses an invite that leaves both flags false (or out). The link needs a sign-in, so it is only for
        // the people named, and nobody is emailed: the chat message is the invitation.
        let body = json!({
            "recipients": people.iter().map(|id| json!({ "objectId": id })).collect::<Vec<_>>(),
            "roles": ["write"],
            "requireSignIn": true,
            "sendInvitation": false,
        });
        let call = Call {
            agent: &self.api,
            recorder: self.recorder.as_deref(),
            operation: "share file",
            method: "POST",
            url: &url,
            body: Some(&body),
        };
        let answer = http::call_json(&call, &mut |renewed| {
            let mut h = self.sharepoint_headers(&file.site_url, renewed)?;
            h.push(("Content-Type", "application/json".to_string()));
            Ok(h)
        })?;
        let share = match read_invite(&answer, &file.site_url) {
            Invite::Link(share) => Some(share),
            Invite::Granted => {
                // The grant is what lets them open it; the link is only the address the web client writes beside it.
                log::info!(
                    "share file: the answer carried no sharing link; its shape: {}",
                    crate::watch::masked(&answer)
                );
                None
            }
            Invite::Unusable(why) => {
                // Only the structure, as an unreadable item's is logged: which fields came, never what they held.
                log::warn!(
                    "share file: {why}; the answer's shape: {}",
                    crate::watch::masked(&answer)
                );
                return Err(Error::Unexpected {
                    operation: "share file",
                    detail: "OneDrive's answer had no sharing link on the OneDrive's own host",
                });
            }
        };
        log::info!(
            "shared {} with {} person(s)",
            id_tag(&file.unique_id),
            people.len()
        );
        Ok(share)
    }

    /// Delete the item an upload made, after the send it was for failed. It is named by the item id the upload's own
    /// answer gave, so a file that was already there under the same name (the upload renames rather than replaces) is
    /// never the one removed. Best effort: a failure is logged and left.
    pub(super) fn discard_file(&self, file: &DriveFile) {
        let url = format!(
            "{}/_api/v2.0/drive/items/{}",
            file.site_url,
            urlencode(&file.item_id)
        );
        let call = Call {
            agent: &self.api,
            recorder: self.recorder.as_deref(),
            operation: "remove an upload",
            method: "DELETE",
            url: &url,
            body: None,
        };
        match http::call_json(&call, &mut |renewed| {
            self.sharepoint_headers(&file.site_url, renewed)
        }) {
            Ok(_) => log::info!(
                "removed the upload {} after the send failed",
                id_tag(&file.unique_id)
            ),
            Err(e) => log::warn!(
                "could not remove the upload {} after the send failed: {}",
                id_tag(&file.unique_id),
                e.for_log()
            ),
        }
    }

    /// The chat's members, read fresh (the title cache could name someone who has left, who would then be given the
    /// file). The person is waiting on this send, so a throttled read waits as asked and tries again, at most
    /// [`MEMBER_READ_TRIES`] in all and only while the wait asked for is short; otherwise the refusal is the answer.
    fn members_for_share(&self, live: &super::Live, chat: &str) -> Result<Vec<String>> {
        let mut tries = 1;
        loop {
            match self.fetch_members(live, chat) {
                Err(Error::Throttled { retry_after, .. })
                    if tries < MEMBER_READ_TRIES
                        && retry_after.unwrap_or(MAX_MEMBER_READ_WAIT) <= MAX_MEMBER_READ_WAIT =>
                {
                    let wait = retry_after.unwrap_or(MAX_MEMBER_READ_WAIT);
                    log::info!(
                        "share file: members read throttled; trying again in {} ms",
                        wait.as_millis()
                    );
                    std::thread::sleep(wait);
                    tries += 1;
                }
                other => return other,
            }
        }
    }
}

/// How many times a send reads the chat's members while the service throttles it.
const MEMBER_READ_TRIES: u32 = 3;
/// The longest a send waits on a throttled members read before giving up with the refusal.
const MAX_MEMBER_READ_WAIT: Duration = Duration::from_secs(5);

/// A channel (`19:...@thread.tacv2`, older `@thread.skype`), whose files live in the team's site, not the sender's
/// OneDrive.
fn is_channel(chat: &str) -> bool {
    chat.ends_with("@thread.tacv2") || chat.ends_with("@thread.skype")
}

#[cfg(test)]
mod tests {
    use super::*;

    const SITE: &str = "https://contoso-my.sharepoint.com/personal/ada_contoso_com";

    pub(super) fn upload_answer(site: &str) -> Value {
        json!({
            "id": "01ABCDEF2GHIJ",
            "name": "Report 1.PDF",
            "webUrl": format!("{site}/Documents/Microsoft%20Teams%20Chat%20Files/Report%201.PDF"),
            "parentReference": { "driveId": "b!abc-DEF_123" },
            "sharepointIds": {
                "listId": "11111111-2222-3333-4444-555555555555",
                "listItemUniqueId": "AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE",
                "siteId": "66666666-7777-8888-9999-000000000000",
                "siteUrl": site,
                "webId": "12345678-1234-1234-1234-123456789abc",
            },
        })
    }

    /// Upload a file to a 1:1 chat with the given replies after the upload, then send it; the requests seen and the
    /// send's result.
    fn send_a_file_with(
        after_upload: Vec<crate::testserver::Reply>,
    ) -> (Vec<crate::testserver::Seen>, Result<crate::Msg>) {
        use crate::teams::tests::{ADA, ME, backend};
        use crate::testserver::{Reply, serve};
        use crate::{Backend, OutgoingFile};
        let site = "{origin}/personal/ada";
        let mut replies = vec![
            Reply::status(200).json(&json!({ "sharepointIds": { "siteUrl": site } }).to_string()),
            Reply::status(201).json(&upload_answer(site).to_string()),
        ];
        replies.extend(after_upload);
        let server = serve(replies);
        let mut b = backend(&server);
        b.graph_base = server.origin().to_string();
        *lock(&b.graph) = Some(("graph-token".into(), now() + 3600));
        *lock(&b.sharepoint) = Some(("127.0.0.1".into(), "sp-token".into(), now() + 3600));
        let chat = format!("19:{ME}_{ADA}@unq.gbl.spaces");
        let file = OutgoingFile::new("a.txt".into(), None, std::sync::Arc::new(b"text".to_vec()));
        let uploaded = b.upload(&chat, &file).unwrap();
        let sent = b.send_with_files(&chat, "<p>here</p>", &[], None, &[uploaded]);
        (server.seen(), sent)
    }

    #[test]
    fn a_throttled_members_read_waits_as_asked_and_a_long_wait_is_the_answer() {
        use crate::teams::tests::{ADA, ME};
        use crate::testserver::Reply;
        let members = || {
            Reply::status(200).json(
                &json!({ "members": [{ "id": format!("8:orgid:{ME}") }, { "id": format!("8:orgid:{ADA}") }] })
                    .to_string(),
            )
        };
        let throttled = |secs: &str| Reply::status(429).header("Retry-After", secs).json("{}");
        let (seen, sent) = send_a_file_with(vec![
            throttled("0"),
            throttled("0"),
            members(),
            Reply::status(200).json(
                &json!({ "value": [{ "id": "aaaa1111-bbbb-2222-cccc-333333333333", "link": { "webUrl": "{origin}/:b:/g/shared" } }] })
                    .to_string(),
            ),
            Reply::status(201).json(r#"{"OriginalArrivalTime": 1793095260000}"#),
        ]);
        assert!(sent.is_ok(), "{sent:?}");
        assert_eq!(
            seen.len(),
            7,
            "two refusals, the members, the grant and the send"
        );

        let (seen, sent) = send_a_file_with(vec![throttled("0"), throttled("0"), throttled("0")]);
        assert!(matches!(sent, Err(Error::Throttled { .. })), "{sent:?}");
        assert_eq!(seen.len(), 5, "three reads in all, and nothing sent");

        let (seen, sent) = send_a_file_with(vec![throttled("60")]);
        assert!(matches!(sent, Err(Error::Throttled { .. })), "{sent:?}");
        assert_eq!(
            seen.len(),
            3,
            "a long wait is not waited out with the person watching"
        );
    }

    #[test]
    fn a_file_goes_to_onedrive_is_shared_with_the_others_in_the_chat_and_listed_in_the_message() {
        use crate::teams::tests::{ADA, ME, backend};
        use crate::testserver::{Reply, serve};
        use crate::{Backend, OutgoingFile};
        let site = "{origin}/personal/ada";
        let server = serve(vec![
            Reply::status(200).json(&json!({ "sharepointIds": { "siteUrl": site } }).to_string()),
            Reply::status(201).json(&upload_answer(site).to_string()),
            Reply::status(200).json(
                &json!({ "members": [{ "id": format!("8:orgid:{ME}") }, { "id": format!("8:orgid:{ADA}") }, { "id": "28:bot" }] })
                    .to_string(),
            ),
            Reply::status(200).json(
                &json!({ "value": [{ "id": "aaaa1111-bbbb-2222-cccc-333333333333", "link": { "webUrl": "{origin}/:b:/g/shared" } }] })
                    .to_string(),
            ),
            Reply::status(201).json(r#"{"OriginalArrivalTime": 1793095260000}"#),
        ]);
        let mut b = backend(&server);
        b.graph_base = server.origin().to_string();
        *lock(&b.graph) = Some(("graph-token".into(), now() + 3600));
        *lock(&b.sharepoint) = Some(("127.0.0.1".into(), "sp-token".into(), now() + 3600));
        let chat = format!("19:{ME}_{ADA}@unq.gbl.spaces");
        let report = OutgoingFile::new(
            "Report.pdf".into(),
            None,
            std::sync::Arc::new(b"%PDF-1.7 not a picture".to_vec()),
        );
        let uploaded = b.upload(&chat, &report).unwrap();
        assert!(!uploaded.picture);
        assert_eq!(uploaded.name, "Report 1.PDF", "the name OneDrive gave it");
        let sent = b
            .send_with_files(&chat, "<p>here</p>", &[], None, &[uploaded])
            .unwrap();

        let seen = server.seen();
        assert_eq!(seen.len(), 5);
        let (find, put, members, invite, post) = (&seen[0], &seen[1], &seen[2], &seen[3], &seen[4]);
        assert_eq!(find.path, "/me/drive/root?$select=sharepointIds,webUrl");
        assert_eq!(find.header("authorization"), Some("Bearer graph-token"));
        assert_eq!(put.method, "PUT");
        assert!(
            put.path.starts_with("/personal/ada/_api/v2.0/drive/root:/Microsoft%20Teams%20Chat%20Files/Report.pdf:/content?@name.conflictBehavior=rename"),
            "{}",
            put.path
        );
        assert_eq!(put.header("authorization"), Some("Bearer sp-token"));
        assert_eq!(put.body, "%PDF-1.7 not a picture");
        assert!(members.path.contains("/v1/threads/"), "{}", members.path);
        assert_eq!(
            invite.path,
            "/personal/ada/_api/v2.0/sites/root/items/aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee/driveItem/invite"
        );
        assert_eq!(invite.header("authorization"), Some("Bearer sp-token"));
        let grant: Value = serde_json::from_str(&invite.body).unwrap();
        assert_eq!(
            grant,
            json!({
                "recipients": [{ "objectId": ADA }],
                "roles": ["write"],
                "requireSignIn": true,
                "sendInvitation": false,
            }),
            "everyone in the chat but the sender, and no bot; signed in, nobody emailed"
        );

        let message: Value = serde_json::from_str(&post.body).unwrap();
        assert_eq!(message["content"], "<p>here</p>");
        assert_eq!(
            message["amsreferences"],
            json!([]),
            "no preview for a file that is not a picture"
        );
        let files: Value =
            serde_json::from_str(message["properties"]["files"].as_str().unwrap()).unwrap();
        assert_eq!(files[0]["fileName"], "Report 1.PDF");
        assert_eq!(
            files[0]["fileInfo"]["shareUrl"],
            format!("{}/:b:/g/shared", server.origin())
        );
        assert_eq!(
            files[0]["filePreview"],
            json!({ "previewUrl": "", "previewWidth": 0, "previewHeight": 0 })
        );
        assert_eq!(sent.attachments.len(), 1);
        assert_eq!(sent.attachments[0].name, "Report 1.PDF");
    }

    #[test]
    fn a_picture_file_is_still_a_file_with_a_preview_the_message_shows() {
        use crate::teams::tests::{ME, backend};
        use crate::testserver::{Reply, serve};
        use crate::{Backend, OutgoingFile};
        let site = "{origin}/personal/ada";
        let preview = "0-eus-d2-0123abcd";
        let server = serve(vec![
            Reply::status(200).json(&json!({ "sharepointIds": { "siteUrl": site } }).to_string()),
            Reply::status(201).json(&format!(r#"{{"id":"{preview}"}}"#)),
            Reply::status(201).body(""),
            Reply::status(201).json(&upload_answer(site).to_string()),
            // Notes to self: nobody else to share with.
            Reply::status(200)
                .json(&json!({ "members": [{ "id": format!("8:orgid:{ME}") }] }).to_string()),
            Reply::status(201).json(r#"{"OriginalArrivalTime": 1793095260000}"#),
        ]);
        let mut b = backend(&server);
        b.graph_base = server.origin().to_string();
        *lock(&b.graph) = Some(("graph-token".into(), now() + 3600));
        *lock(&b.sharepoint) = Some(("127.0.0.1".into(), "sp-token".into(), now() + 3600));
        let mut png = Vec::new();
        image::RgbImage::new(4, 3)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let shot = OutgoingFile::new("shot.png".into(), None, std::sync::Arc::new(png));
        let uploaded = b.upload("48:notes", &shot).unwrap();
        assert!(!uploaded.picture, "a file, not a picture in the message");
        b.send_with_files("48:notes", "", &[], None, &[uploaded])
            .unwrap();

        let seen = server.seen();
        assert_eq!(seen.len(), 6, "no grant for a chat of one");
        assert_eq!(seen[1].header("x-ams-post-sharing-mode"), Some("Attached"));
        let made: Value = serde_json::from_str(&seen[1].body).unwrap();
        assert_eq!(made["sharingMode"], "Attached");
        let message: Value = serde_json::from_str(&seen[5].body).unwrap();
        assert_eq!(message["amsreferences"], json!([preview]));
        let files: Value =
            serde_json::from_str(message["properties"]["files"].as_str().unwrap()).unwrap();
        assert_eq!(files[0]["filePreview"]["previewWidth"], 4);
        assert_eq!(
            files[0]["fileInfo"]["shareUrl"],
            Value::Null,
            "nobody was given it"
        );
        assert_eq!(files[0]["fileInfo"]["shareId"], Value::Null);
    }
    #[test]
    fn a_grant_whose_answer_has_no_link_is_sent_without_a_share_and_one_with_a_foreign_link_is_not_sent()
     {
        use crate::teams::tests::{ADA, ME};
        use crate::testserver::Reply;
        let members = || {
            Reply::status(200).json(
                &json!({ "members": [{ "id": format!("8:orgid:{ME}") }, { "id": format!("8:orgid:{ADA}") }] })
                    .to_string(),
            )
        };
        let (seen, sent) = send_a_file_with(vec![
            members(),
            Reply::status(200).json(
                &json!({ "value": [{
                    "id": "aTowIy5mfG1lbWJlcnNoaXB8eA",
                    "roles": ["write"],
                    "grantedToV2": { "user": { "id": ADA } },
                    "invitation": { "signInRequired": true }
                }] })
                .to_string(),
            ),
            Reply::status(201).json(r#"{"OriginalArrivalTime": 1793095260000}"#),
        ]);
        assert!(sent.is_ok(), "{sent:?}");
        assert_eq!(seen.len(), 5, "the grant was made, so the message goes");
        let message: Value = serde_json::from_str(&seen[4].body).unwrap();
        let files: Value =
            serde_json::from_str(message["properties"]["files"].as_str().unwrap()).unwrap();
        assert_eq!(files[0]["fileInfo"]["shareUrl"], Value::Null);
        assert_eq!(files[0]["fileInfo"]["shareId"], Value::Null);

        let (seen, sent) = send_a_file_with(vec![
            members(),
            Reply::status(200).json(
                &json!({ "value": [{ "id": "aaaa1111-bbbb-2222-cccc-333333333333", "link": { "webUrl": "https://evil.example/:b:/g/x" } }] })
                    .to_string(),
            ),
        ]);
        let err = sent.unwrap_err();
        assert!(!err.delivery_unknown(), "{err:?}");
        assert_eq!(seen.len(), 4, "a link to another host sends nothing");
    }
    #[test]
    fn an_upload_no_message_names_is_deleted_by_its_own_item_id_and_only_a_file_is() {
        use crate::teams::tests::{ADA, ME, backend};
        use crate::testserver::{Reply, serve};
        use crate::{Backend, OutgoingFile, Uploaded};
        let site = "{origin}/personal/ada";
        let server = serve(vec![
            Reply::status(200).json(&json!({ "sharepointIds": { "siteUrl": site } }).to_string()),
            Reply::status(201).json(&upload_answer(site).to_string()),
            Reply::status(204).body(""),
            // A second removal that the service refuses: said in the log, nothing else.
            Reply::status(404).json(r#"{"error":{"code":"itemNotFound"}}"#),
        ]);
        let mut b = backend(&server);
        b.graph_base = server.origin().to_string();
        *lock(&b.graph) = Some(("graph-token".into(), now() + 3600));
        *lock(&b.sharepoint) = Some(("127.0.0.1".into(), "sp-token".into(), now() + 3600));
        let chat = format!("19:{ME}_{ADA}@unq.gbl.spaces");
        let file = OutgoingFile::new("a.zip".into(), None, std::sync::Arc::new(b"zip".to_vec()));
        let uploaded = b.upload(&chat, &file).unwrap();
        let picture = Uploaded::new("p.png".into(), true, "0-eus-d2-0123abcd".into());
        let foreign = Uploaded::new("x".into(), false, "file:{\"not\":\"ours\"}".into());
        b.discard_uploads(&[picture, foreign, uploaded.clone(), uploaded]);

        let seen = server.seen();
        assert_eq!(
            seen.len(),
            4,
            "a picture and a stranger's reference send nothing"
        );
        let item = DriveFile::from_reference(&seen_reference())
            .unwrap()
            .item_id;
        for delete in &seen[2..] {
            assert_eq!(delete.method, "DELETE");
            assert_eq!(
                delete.path,
                format!("/personal/ada/_api/v2.0/drive/items/{}", urlencode(&item))
            );
            assert_eq!(delete.header("authorization"), Some("Bearer sp-token"));
        }
    }

    /// The reference `upload_answer` makes, as the app would hold it.
    fn seen_reference() -> String {
        let site = SITE;
        DriveFile::from_upload(&upload_answer(site), site, None)
            .unwrap()
            .reference()
    }
    #[test]
    fn a_failed_grant_sends_nothing_and_says_so() {
        use crate::teams::tests::{ADA, ME, backend};
        use crate::testserver::{Reply, serve};
        use crate::{Backend, OutgoingFile};
        let site = "{origin}/personal/ada";
        let server = serve(vec![
            Reply::status(200).json(&json!({ "sharepointIds": { "siteUrl": site } }).to_string()),
            Reply::status(201).json(&upload_answer(site).to_string()),
            Reply::status(200)
                .json(&json!({ "members": [{ "id": format!("8:orgid:{ADA}") }] }).to_string()),
            // The connection drops: whether the grant happened is not known, but no message went.
            Reply::hang_up(),
        ]);
        let mut b = backend(&server);
        b.graph_base = server.origin().to_string();
        *lock(&b.graph) = Some(("graph-token".into(), now() + 3600));
        *lock(&b.sharepoint) = Some(("127.0.0.1".into(), "sp-token".into(), now() + 3600));
        let chat = format!("19:{ME}_{ADA}@unq.gbl.spaces");
        let file = OutgoingFile::new("a.txt".into(), None, std::sync::Arc::new(b"text".to_vec()));
        let uploaded = b.upload(&chat, &file).unwrap();
        let err = b
            .send_with_files(&chat, "<p>x</p>", &[], None, &[uploaded])
            .unwrap_err();
        assert!(!err.delivery_unknown(), "refused before the send: {err:?}");
        assert_eq!(server.seen().len(), 4, "no message was sent");
    }
    #[test]
    fn only_a_personal_onedrive_site_takes_the_sharepoint_token() {
        assert!(is_onedrive_site(SITE));
        for bad in [
            "http://contoso-my.sharepoint.com/personal/ada",
            "https://contoso.sharepoint.com/personal/ada",
            "https://evil.example/personal/ada",
            "https://contoso-my.sharepoint.com.evil.example/personal/ada",
            "https://-my.sharepoint.com/personal/ada",
            "https://contoso-my.sharepoint.com/personal/ada/Documents",
            "https://contoso-my.sharepoint.com/sites/team",
            "https://contoso-my.sharepoint.com/personal/ada?x=1",
            "https://user@contoso-my.sharepoint.com/personal/ada",
            "https://contoso-my.sharepoint.com:8443/personal/ada",
        ] {
            assert!(!is_onedrive_site(bad), "{bad}");
        }
    }

    #[test]
    fn an_upload_becomes_a_reference_and_back_and_a_files_entry_like_the_web_clients() {
        let file = DriveFile::from_upload(
            &upload_answer(SITE),
            SITE,
            Some(("0-eus-d1-abc".into(), 640, 480)),
        )
        .expect("a file");
        assert_eq!(file.name, "Report 1.PDF");
        assert_eq!(file.file_type, "pdf");
        assert_eq!(file.unique_id, "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee");
        assert_eq!(
            DriveFile::from_reference(&file.reference()),
            Some(file.clone())
        );

        let share = Share {
            url: "https://contoso-my.sharepoint.com/:b:/g/personal/ada/xyz".into(),
            id: "aaaa1111-bbbb-2222-cccc-333333333333".into(),
        };
        let entry = file.entry(Some(&share), "https://us-api.asm.skype.com");
        assert_eq!(entry["@type"], "http://schema.skype.com/File");
        assert_eq!(entry["permissionScope"], "SpecificPeople");
        assert_eq!(entry["fileInfo"]["shareUrl"], share.url.as_str());
        assert_eq!(entry["baseUrl"], format!("{SITE}/"));
        assert_eq!(entry["sharepointIds"]["siteUrl"], SITE);
        assert_eq!(
            entry["filePreview"]["previewUrl"],
            "https://us-api.asm.skype.com/v1/objects/0-eus-d1-abc/views/imgo"
        );
        assert_eq!(file.preview_id(), Some("0-eus-d1-abc"));
    }

    #[test]
    fn an_upload_or_reference_naming_another_site_or_odd_ids_is_not_used() {
        let mut elsewhere = upload_answer(SITE);
        elsewhere["sharepointIds"]["siteUrl"] =
            json!("https://other-my.sharepoint.com/personal/eve");
        assert!(DriveFile::from_upload(&elsewhere, SITE, None).is_none());
        let mut moved = upload_answer(SITE);
        moved["webUrl"] = json!("https://evil.example/x");
        assert!(DriveFile::from_upload(&moved, SITE, None).is_none());
        let mut odd = upload_answer(SITE);
        odd["id"] = json!("01AB/../x");
        assert!(DriveFile::from_upload(&odd, SITE, None).is_none());
        let mut no_guid = upload_answer(SITE);
        no_guid["sharepointIds"]["listItemUniqueId"] = json!("not-a-guid");
        assert!(DriveFile::from_upload(&no_guid, SITE, None).is_none());

        assert!(
            DriveFile::from_reference("0-eus-d1-abc 10 10").is_none(),
            "a picture's"
        );
        assert!(DriveFile::from_reference("file:{}").is_none());
    }

    #[test]
    fn the_sharing_link_must_be_on_the_onedrives_own_host() {
        let answer = |url: &str| json!({ "value": [{ "id": "aaaa1111-bbbb-2222-cccc-333333333333", "link": { "webUrl": url } }] });
        assert!(matches!(
            read_invite(&answer("https://contoso-my.sharepoint.com/:b:/g/x"), SITE),
            Invite::Link(_)
        ));
        assert_eq!(
            read_invite(&answer("https://evil.example/:b:/g/x"), SITE),
            Invite::Unusable("no link is on the OneDrive's own host")
        );
        assert!(matches!(
            read_invite(&json!({ "value": [] }), SITE),
            Invite::Unusable(_)
        ));
        assert!(matches!(read_invite(&json!({}), SITE), Invite::Unusable(_)));
    }

    #[test]
    fn a_link_with_an_odd_id_or_no_address_is_refused_not_read_as_no_link() {
        let good = json!({ "id": "aaaa1111-bbbb-2222-cccc-333333333333", "link": { "webUrl": "https://contoso-my.sharepoint.com/:b:/g/x" } });
        let bad_host = json!({ "id": "aaaa1111-bbbb-2222-cccc-333333333333", "link": { "webUrl": "https://evil.example/x" } });
        // A good one after one on another host is still the one found.
        assert!(matches!(
            read_invite(&json!({ "value": [bad_host.clone(), good.clone()] }), SITE),
            Invite::Link(_)
        ));
        // A link with an id that would not be safe in a message is refused, not read as "no link".
        let odd_id = json!({ "id": "a/b", "link": { "webUrl": "https://contoso-my.sharepoint.com/:b:/g/x" } });
        assert_eq!(
            read_invite(&json!({ "value": [odd_id] }), SITE),
            Invite::Unusable("a permission's id is not a plain id")
        );
        let no_address =
            json!({ "id": "aaaa1111-bbbb-2222-cccc-333333333333", "link": { "type": "edit" } });
        assert_eq!(
            read_invite(&json!({ "value": [no_address] }), SITE),
            Invite::Unusable("a link has no address")
        );
    }

    #[test]
    fn permissions_with_no_link_are_a_grant_that_was_made() {
        let granted = json!({ "value": [{
            "id": "aTowIy5mfG1lbWJlcnNoaXB8eA",
            "roles": ["write"],
            "grantedToV2": { "user": { "displayName": "Sid", "id": "aaaa1111-bbbb-2222-cccc-333333333333" } },
            "invitation": { "signInRequired": true }
        }] });
        assert_eq!(read_invite(&granted, SITE), Invite::Granted);
    }

    #[test]
    fn an_extension_is_the_last_plain_suffix() {
        assert_eq!(extension("Shot 2026-12-03.PNG"), "png");
        assert_eq!(extension("README"), "");
        assert_eq!(extension(".profile"), "");
        assert_eq!(extension("a.tar.gz"), "gz");
        assert_eq!(extension("odd.ex t"), "");
    }
}
