# RoadPulse project site

A one-page site for drivers: what RoadPulse shows, how the app works, what it shares and never shares, and how to join testing.

Plain HTML and CSS in `index.html`, no build step and no JavaScript, so it loads quickly on mobile data (about 450 KB with images). Serve the folder with any static web server, or open `index.html` directly.

Before publishing:

- Replace `testers@example.com` in the "Email us to join" link with the real testing address.
- Images in `img/` are WebP copies of the screenshots in `../docs`. When the screenshots change, regenerate them (map shots 1400 px wide, phone shots 540 px wide).
