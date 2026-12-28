# Korupsi Mobile

Expo app that pairs with your Mac over the local network (scan a QR, like Expo Go) and lets you:

- **Claude** — chat with Claude Code running on the Mac, see its replies and tool calls live, stop a turn, start a new chat.
- **Terminal** — run shell commands in the working folder and stream their output.
- **Folder** — browse the Mac and pick the working folder.

## Run

1. On the Mac, open Korupsi and choose **File ▸ Connect Phone…** (or the iPhone button in Vibe's sidebar footer /
   Lock In's status bar). It shows a QR with `korupsi://pair?host=…&port=8787&token=…`. Once paired, the bridge starts
   with Korupsi. Without the app, `../mobile-bridge` (Node) speaks the same protocol.

2. Start the app:

   ```bash
   cd apps/mobile && npm install && npx expo start
   ```

   Open it in Expo Go (or a dev build), tap through to the scanner and scan the bridge's QR.
   Phone and Mac must be on the same Wi-Fi. The pairing is remembered and reconnects automatically.

## Security

The bridge gives whoever holds the token a shell and Claude on your Mac. The token is random per bridge run
(set `KORUPSI_BRIDGE_TOKEN` to keep it stable), traffic is plain `ws://` on the LAN only — don't expose the port to the internet.
Claude runs with `--permission-mode acceptEdits` by default (`--permission-mode` / `KORUPSI_PERMISSION_MODE` to change).
