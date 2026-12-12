import Foundation

/// Finds the signed-in account in the responses that follow a successful sign-in.
enum AccountIdentity {
    struct Identity: Equatable, Sendable {
        let account: YouTubeTVAccount
        /// Sent back to YouTube with later requests; it lets YouTube serve what only this
        /// account's channel may watch.
        let pageID: String?
    }

    /// Reads the account list the TV app shows after sign-in.
    /// A Google account can own several channels; the one YouTube selected is the account just signed in.
    /// Names in this list are display text, which YouTube writes either as a plain string or
    /// as a text node, so both are read.
    static func account(inAccountsList json: JSON) -> Identity? {
        let items = json["contents"].descendants(ofKey: "accountItem")
        guard !items.isEmpty else { return nil }
        let item = items.first { $0["isSelected"].bool == true }
            ?? items.first { $0["hasChannel"].bool != false }
            ?? items[0]
        guard let name = displayText(item["accountName"]), !name.isEmpty else { return nil }

        let byline = displayText(item["accountByline"])
        let email = byline.flatMap { $0.contains("@") ? $0 : nil }
        let handle = displayText(item["channelHandle"]).flatMap { $0.isEmpty ? nil : $0 }
        let pageID = item["serviceEndpoint"].descendants(ofKey: "pageIdToken").compactMap { $0["pageId"].string }.first
        let identity = pageID.map { "page:" + $0 }
            ?? email.map { "email:" + $0 }
            ?? handle
            ?? name
        return Identity(
            account: YouTubeTVAccount(
                id: identity,
                name: name,
                email: email,
                handle: handle,
                avatarURL: ValueParser.thumbnailURL(inContainer: item["accountPhoto"])
            ),
            pageID: pageID
        )
    }

    private static func displayText(_ node: JSON) -> String? {
        node.text ?? node.string
    }

}
