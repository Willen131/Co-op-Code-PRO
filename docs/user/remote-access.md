# Local access

Start the server on your computer and use the local URL it prints. See the [installation instructions](../../README.md).

## Connect a phone with Tailscale

Install Tailscale on the computer and phone. Sign in with the same Tailscale user on both devices.
In the [Tailscale DNS settings](https://login.tailscale.com/admin/dns), enable **MagicDNS** and
**HTTPS Certificates**.

1. In the desktop app, open **Settings → Mobile Access** and choose **Check again**.
2. Enable **Tailscale mobile access**, then generate a pairing QR code. It expires after three
   minutes and can be used once.
3. In the Co-op Code Android app, choose **Scan pairing code**, or paste the desktop pairing link. The app remembers the paired computer. For browser access, scan the code with your phone camera and open the link. You can open existing
   Code threads, send messages, and respond to approvals. Work runs on the computer.
4. Use **Paired devices** on the computer to remove a phone's access. Turning Mobile Access off
   disconnects all phones. The app does this on quit by default.

On a paired phone, select **Add project → Local folder** to browse directories on the computer and open a session there. You can also enter an absolute path, including a different drive on Windows. The **Files** tab uses the sharing scope configured on the computer.

A paired phone can switch API delegation on or off from the model picker or **Settings → API delegation**. This changes the setting for the whole environment. Configure model credentials and delegation targets on the desktop.

In the Android app, **Chats** opens your conversations, **Usage** shows the computer’s usage totals and lets you refresh API usage and subscription balances, and **Settings → API delegation** opens the environment switch. **Files** opens shared folders. Tap a file for a preview, or choose **Save and open with…** to use another app. PDFs support paging and zoom, Markdown supports source view, and audio and video use the phone’s installed codecs. Large media streams in chunks from an updated desktop. Older desktop builds support their existing file size limit and may require an update to show usage.

On Android, **Save file** lets you choose a destination such as **Downloads**. While saving, the bar above the tabs shows the file name, percentage and bytes written. You can switch tabs during a save. Wait for **File saved** before closing the app.

From a phone conversation, select a project file link to resolve it against the computer’s current shared folders. In the Android app choose **Open file** to use the Files viewer, then use Android Back to return to the conversation. The desktop and the app must both support this handoff.

In the phone browser, open **Settings → Mobile Access** to browse shared files. The default scope follows the current project on the desktop. From the same settings page on the desktop, choose **Project and selected folders** to add or remove directories, or **All local drives** to browse across disks. Narrowing the scope applies to subsequent requests. Phone file sharing is read-only. Hidden entries, private-key files, server state and linked paths are excluded. Text previews support UTF-8 files up to 1 MiB. The browser supports images and downloads up to 16 MiB.

The computer must remain running and connected to Tailscale. You can add the web page to your
phone's home screen after pairing. If the connection is slow on the same LAN, check proxy rules
such as Clash TUN. On Windows, place a DIRECT rule for `tailscaled.exe` before the proxy rules.
On each device using a proxy, also route `100.64.0.0/10` and `*.ts.net` through DIRECT.
