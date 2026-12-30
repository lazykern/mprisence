import { test } from "node:test";
import assert from "node:assert/strict";
import { tidyMetadata } from "./text.ts";

test("collapses whitespace in every name", () => {
  assert.deepEqual(
    tidyMetadata({
      title: "  Flicker\n   mood ",
      artist: ["Forss\n      & Friends", "  "],
      album: "Soul\thack",
      album_artist: [" Forss "],
    }),
    {
      title: "Flicker mood",
      artist: ["Forss & Friends"],
      album: "Soul hack",
      album_artist: ["Forss"],
    },
  );
});
