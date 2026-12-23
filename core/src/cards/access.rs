use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A membership badge says who may watch. It does not say whether the viewer has joined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardAccess {
    Offer,
    MembersOnly,
}

/// The TV app opens an offer flow for episodes that otherwise look like ordinary videos.
fn opens_offer(command: &Value, id: &str) -> bool {
    let is_offer = |action: &Value| {
        action["ypcGetOffersEndpoint"].is_object()
            || action["ypcGetCartEndpoint"].is_object()
            || action["logFlowLoggingEventCommand"]["flowEventMetadata"]["ypcCujContext"]
                .is_object()
            || action["browseEndpoint"]["browseId"]
                .as_str()
                .is_some_and(|target| target.starts_with("SC") && target.len() == 24)
    };
    super::opens_movie(command, id)
        || is_offer(command)
        || command["commandExecutorCommand"]["commands"]
            .as_array()
            .is_some_and(|actions| actions.iter().any(is_offer))
}

fn badge(value: &Value) -> Option<CardAccess> {
    use CardAccess::*;
    match value["style"]
        .as_str()
        .or_else(|| value["badgeStyle"].as_str())
    {
        Some(
            "BADGE_STYLE_TYPE_MEMBERS_ONLY"
            | "BADGE_STYLE_TYPE_SPONSORS_ONLY"
            | "BADGE_MEMBERS_ONLY",
        ) => return Some(MembersOnly),
        Some(
            "BADGE_STYLE_TYPE_YPC"
            | "BADGE_YPC"
            | "BADGE_STYLE_TYPE_PROMOTED"
            | "BADGE_PROMOTED"
            | "BADGE_STYLE_TYPE_PREMIUM"
            | "BADGE_PREMIUM",
        ) => return Some(Offer),
        _ => {}
    }
    // A few responses have only the visible badge. Never search the title or byline.
    let label = value["label"].as_str().or_else(|| value["text"].as_str())?;
    match label.trim().to_ascii_lowercase().as_str() {
        "members only" | "members-only" | "members first" | "early access for members" => {
            Some(MembersOnly)
        }
        "buy or rent" | "rent or buy" | "free with ads" | "buy" | "rent" | "subscribe to watch"
        | "purchase required" | "free with premium" | "try it free" | "free trial" | "try now" => {
            Some(Offer)
        }
        _ => None,
    }
}

/// Membership cannot grant access to a separate purchase offer on the same card.
fn strongest(signals: impl Iterator<Item = CardAccess>) -> Option<CardAccess> {
    let mut result = None;
    for signal in signals {
        if signal == CardAccess::Offer {
            return Some(signal);
        }
        result = Some(signal);
    }
    result
}

/// Only visit badge containers on the card itself. Menus, channel badges, descriptions and
/// nested recommendations can refer to a different product or a paid promotion in a free upload.
fn badges(node: &Value) -> Option<CardAccess> {
    if let Some(items) = node.as_array() {
        return strongest(items.iter().filter_map(badges));
    }
    let fields = node.as_object()?;
    strongest(fields.iter().filter_map(|(key, value)| match key.as_str() {
        "metadataBadgeRenderer" | "badgeViewModel" | "thumbnailBadgeViewModel" => badge(value),
        "badges"
        | "badge"
        | "thumbnailBadges"
        | "metadata"
        | "tileMetadataRenderer"
        | "lines"
        | "lineRenderer"
        | "items"
        | "lineItemRenderer"
        | "header"
        | "tileHeaderRenderer"
        | "thumbnailOverlays"
        | "contentImage"
        | "thumbnailViewModel"
        | "overlays"
        | "thumbnailBottomOverlayViewModel"
        | "thumbnailOverlayBadgeViewModel"
        | "lockupMetadataViewModel"
        | "contentMetadataViewModel"
        | "metadataRows"
        | "metadataParts" => badges(value),
        _ => None,
    }))
}

pub(super) fn classify(node: &Value, id: &str) -> Option<CardAccess> {
    if node["isPaid"] == true
        || [
            &node["onSelectCommand"],
            &node["rendererContext"]["commandContext"]["onTap"]["innertubeCommand"],
            &node["navigationEndpoint"],
        ]
        .into_iter()
        .any(|command| command.is_object() && opens_offer(command, id))
    {
        return Some(CardAccess::Offer);
    }
    badges(node).or_else(|| (node["isMembersOnly"] == true).then_some(CardAccess::MembersOnly))
}
