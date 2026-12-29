# Feature Recommendations

## Recommended: Live Account-to-Account Shared Folders

OpsDesk Drive has strong zero-knowledge storage, desktop and Android clients, resumable transfers,
trash, versions, public file and folder snapshots, file requests, and live sync. The main missing
capability is ongoing collaboration between account owners.

Add live shared folders before broader team or organization features. This uses the existing
encrypted node model and sync protocol while providing a clear, high-value workflow:

- Share a folder with another OpsDesk account.
- Let recipients browse shared folders from a dedicated "Shared with me" view.
- Assign owner, editor, or viewer roles.
- Revoke a recipient's access.
- Sync additions, renames, moves, deletes, and versions across devices.
- Preserve server-side Lamport reconciliation and conflict-kept copies.
- Keep invitations and folder membership server-enforced while folder contents remain encrypted.

## MVP Scope

### 1. Invitations and membership

Add a server-mediated invitation flow:

- The owner creates an invitation for an account email or account identifier.
- The recipient accepts or declines the invitation.
- Membership records the recipient, shared node, role, and grant state.
- The owner can revoke access or change a role.
- Shared folders appear only after the recipient accepts.

Membership and role data may be visible to the server, but encrypted file names, file contents,
chunks, manifests, and folder metadata must remain unreadable to the server.

### 2. Encrypted key distribution

Extend the existing keyring so each member receives a wrapped copy of the shared-folder key:

- Reuse the account or device public-key mechanism already used by the vault.
- Never place the shared folder's plaintext key on the server.
- Re-wrap folder keys only for the owner and approved members.
- Use a new key grant when membership is granted or a role is upgraded.
- Remove effective access on revocation by revoking or rotating the folder key.
- Preserve access to already synchronized local copies only according to the chosen offline-policy
  rules.

### 3. Shared-folder sync

Build from the existing live-sync and Lamport conflict behavior:

- Send a shared-node change event to every member.
- Reuse the existing bind, commit, version, and trash rules.
- Keep concurrent edits as kept versions or conflict copies.
- Prevent one member from moving or deleting a node beyond the permissions granted to that role.
- Make revocation immediately effective for future writes and key grants.

### 4. Clients

Add equivalent flows to Windows and Android:

- "Share folder" in context menus and folder actions.
- Invitation and membership management.
- "Shared with me" navigation.
- Clear owner/editor/viewer status.
- Offline behavior and transfer progress consistent with existing local folders.
- Revocation feedback instead of ambiguous network or authentication failures.

## Security and Privacy Invariants

- The server must not receive plaintext folder names or file metadata.
- The server must not receive plaintext chunk keys or plaintext file keys.
- Members must be able to prove node ownership and edit authorization.
- Revocation must prevent future encrypted commits under the shared folder grant.
- A member must not be able to grant their role or key access to another account.
- A viewer must not be able to create, replace, move, restore, or delete shared nodes.
- Invitation acceptance and key grant operations must be auditable locally and in account activity.
- Existing public share links must remain isolated from account membership and folder-key grants.

## Delivery Milestones

1. **Server membership model**
   - Invitations, roles, membership state, and revocation.
   - Authorization checks on all shared-node commits and restore operations.
2. **Crypto key distribution**
   - Shared-folder key wrapping and grant rotation.
   - Member acceptance and recovery behavior.
3. **Core synchronization**
   - Shared-node event delivery and conflict handling.
   - Integration tests across two accounts and multiple devices.
4. **Windows MVP**
   - Share management, shared-folder navigation, role state, and revoke/change-role actions.
5. **Android MVP**
   - The same invite, acceptance, navigation, and permissions workflows.
6. **Hardening**
   - Key rotation on last-owner or final-member revocation scenarios.
   - Offline-device behavior, stale grants, and malicious-server tests.

## Acceptance Criteria

- Two accounts can share a folder and both can see live encrypted changes.
- An editor can add and replace files but cannot change membership.
- A viewer cannot modify shared nodes or create invitations.
- Revoking a member prevents that member's next shared-folder commit.
- A member's offline copy is handled according to an explicitly tested offline-policy rule.
- Concurrent edits remain recoverable through versions or conflict copies.
- Raw server storage contains no plaintext names or file contents for shared-folder nodes.
- Windows and Android expose the complete MVP flow without separate or divergent semantics.
