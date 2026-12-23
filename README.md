# Skip: Search MCP

> [!WARNING]
> This project is archived and continued in RinAgent: https://github.com/catilgrass/rin-agent

> "I give up, I asked you to search, not to scan my whole disk!"

## Introduction

`skip-mcp` is a long-running file search MCP. On startup it indexes a directory and keeps up with changes while running, holding file metadata and a content cache in memory, so querying content is more efficient than `grep` and won't block for a long time on cache files.

## Installation

```bash
cargo install --path .
```

## Usage

```bash
skip-mcp [directory] [--port <port>]
```

Indexes the current directory and listens on `127.0.0.1:8766` by default.

- Streamable HTTP: `http://127.0.0.1:8766/mcp`

## Configuration

Zed:

```json
{
  "context_servers": {
    "skip-mcp": {
      "url": "http://127.0.0.1:8766/mcp"
    }
  }
}
```

Other clients can register the same Streamable HTTP URL.

## Tools

- `tree`: list files under a path, with sizes.
- `outline`: symbols of a file, or a directory skeleton.
- `search_code`: search indexed content.
- `search_files`: fuzzy file-name search.
- `read`: read a line range.
- `index_status`: report index state and progress.

## License

On MIT License: [LICENSE](./LICENSE)
