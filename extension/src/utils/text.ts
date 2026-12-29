import type { MediaMetadata } from "../types";

export function collapseWhitespace(text: string): string {
  return text.replace(/\s+/g, " ").trim();
}

function names(list: string[] | undefined): string[] {
  return (list ?? []).map(collapseWhitespace).filter(Boolean);
}

export function tidyMetadata(metadata: MediaMetadata): MediaMetadata {
  return {
    ...metadata,
    title: metadata.title && collapseWhitespace(metadata.title),
    album: metadata.album && collapseWhitespace(metadata.album),
    artist: names(metadata.artist),
    album_artist: names(metadata.album_artist),
  };
}
