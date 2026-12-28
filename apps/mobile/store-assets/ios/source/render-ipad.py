import subprocess, urllib.parse
C = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
shots = [
  ("01-ai-chat", "AI CODING", "Code with Claude<br>From Anywhere", "Chat with Claude Code running on your Mac, review live edits, and approve tool calls in real time."),
  ("02-terminal", "TERMINAL", "Run Mac Commands<br>in Real Time", "Stream build logs, git status, and test suites directly from your Mac’s working folder."),
  ("03-folders", "PROJECTS", "Switch Projects<br>in One Tap", "Browse folders on your Mac, jump between recent repos, and manage your local connection."),
  ("04-pair", "INSTANT PAIR", "Connect via QR<br>in Seconds", "Pair securely over your local Wi-Fi with a QR scan or 6-digit code. Auto-reconnects every time."),
]
for shot, tag, title, sub in shots:
    url = "file:///tmp/kp/ios/ipad.html?" + urllib.parse.urlencode(dict(shot=shot, tag=tag, title=title, sub=sub))
    subprocess.run([C, "--headless=new", "--hide-scrollbars", "--force-device-scale-factor=2", "--window-size=1032,1376",
                    "--virtual-time-budget=2000", f"--screenshot=/tmp/kp/ios/ipad-{shot}.png", url], stderr=subprocess.DEVNULL)
