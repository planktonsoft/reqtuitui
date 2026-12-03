# reqtuitui

A beautiful and efficient Terminal UI (TUI) for making HTTP requests, built with Rust and Ratatui.

## Features

- **Interactive TUI:** Fast, keyboard-driven interface for crafting and sending HTTP requests.
- **cURL Support:** Import and parse cURL commands directly into the UI.
- **JSON Support:** Built-in JSON formatting and request bodies.
- **Zen Mode:** Full-screen zoom for Headers and Body editors to focus on editing.
- **State Persistence:** Automatically saves your session state and requests history.
- **Persistent Global Cookie Jar:** A central, state-saved store for cookies that automatically injects them into outgoing requests and extracts new cookies from server responses.

## Installation

### Using Homebrew (macOS/Linux)

You can install `reqtuitui` via Homebrew using our custom tap:

```bash
brew install planktonsoft/homebrew-reqtuitui/reqtuitui
```

### Using Cargo

If you have Rust installed, you can easily install `reqtuitui` using `cargo`:

```bash
cargo install reqtuitui
```

### From Source

```bash
git clone https://github.com/planktonsoft/reqtuitui.git
cd reqtuitui
cargo build --release
```
The binary will be located in `target/release/reqtuitui`.

## Usage

Simply run the command in your terminal:

```bash
reqtuitui
```

### Keyboard Shortcuts

`reqtuitui` is heavily keyboard-driven. Here are the primary shortcuts to navigate and use the application efficiently:

#### Global Shortcuts
- **`Tab`**: Switch focus between panes (Sidebar -> URL Bar -> Headers -> Body)
- **`Ctrl + N`**: Create a new request
- **`Ctrl + F`**: Create a new folder
- **`Ctrl + S`**: Save the current request/collection (or save within the Cookie Jar popup)
- **`Ctrl + E`**: Open Environment variables popup
- **`Ctrl + G`**: Open the Global Cookie Jar popup editor
- **`Ctrl + O`**: Import cURL command
- **`Ctrl + Y`**: Cycle HTTP method (GET, POST, PUT, DELETE, PATCH)
- **`Ctrl + B`**: Cycle request body type (None, RawJson, RawText, FormData)
- **`Ctrl + R`**: Rename selected folder or request
- **`F2`**: Toggle Zen Mode (zoom/unzoom) for Headers and Body editors
- **`F3`**: Format JSON request body (when Body editor is focused)
- **`PageUp` / `PageDown`**: Scroll response view up/down (also `Ctrl+U`/`Ctrl+D`)
- **`Ctrl + C`**: Copy response body to clipboard
- **`Esc`**: Close popups or cancel actions

#### Sidebar (List) Controls
When the sidebar is focused:
- **`Up` / `k`**: Move selection up
- **`Down` / `j`**: Move selection down
- **`Enter`**: Toggle folder expansion or execute the selected request
- **`e`**: Edit the URL of the selected request
- **`Delete` / `Backspace`**: Delete the selected item
- **`q`**: Quit application

### Cookie Jar Management

`reqtuitui` keeps a cookie jar that follows the browser rules (RFC 6265), so a cookie only goes back to the server it came from:

1. **Automatic storing:** When a response has `Set-Cookie` headers, the cookies are stored with the host that set them, their `Domain`, `Path`, `Secure` flag and expiry. Cookies a server deletes (`Max-Age=0` or a past `Expires`) are removed.
2. **Automatic sending:** A request gets only the cookies whose host or domain, and path, match its URL. `Secure` cookies are sent only over HTTPS, and expired cookies are never sent. A `Cookie` header you set on the request yourself wins over a jar cookie with the same name.
3. **Viewing/Editing:** Press **`Ctrl + G`** to open the Cookie Jar. Each line is the host, then the cookie in `Set-Cookie` form:
   ```
   api.example.com session=abc123; Path=/; HttpOnly
   example.com theme=dark; Path=/; Domain=example.com
   ```
   Without `Domain`, the cookie is sent only to that exact host. With `Domain`, it is also sent to subdomains. Lines starting with `#` are ignored.
4. **Saving:** Press **`Ctrl + S`** to save. If a line can't be read, the editor stays open and the status line names the line.

Cookies are saved in the local database, whose folder is readable by your user only.

## Contributing

Contributions are welcome! Feel free to open an issue or submit a pull request.

## License

This project is licensed under the terms of the MIT license.
