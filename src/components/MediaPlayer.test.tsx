// @vitest-environment jsdom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, expect, it } from "vitest";
import { AudioPlayer, VideoPlayer, mediaErrorMessage } from "./MediaPlayer";

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
const host = document.createElement("div");
let root: ReturnType<typeof createRoot>;
afterEach(() => { act(() => root.unmount()); host.replaceChildren(); });

it("plays audio with native controls and replaces a dead player with a reason", () => {
  root = createRoot(host);
  act(() => root.render(<AudioPlayer src="asset://localhost/v/song.flac" name="song.flac" ext="flac" />));
  const audio = host.querySelector("audio")!;
  expect(audio.controls).toBe(true);
  expect(audio.getAttribute("src")).toBe("asset://localhost/v/song.flac");
  act(() => { audio.dispatchEvent(new Event("error")); });
  expect(host.querySelector("audio")).toBeNull();
  expect(host.querySelector('[role="alert"]')!.textContent).toContain("cannot play FLAC files like song.flac");
});

it("switches an audio-only Ogg file to the compact layout without reloading it", () => {
  root = createRoot(host);
  act(() => root.render(<VideoPlayer className="media-el" src="asset://x/a.ogg" name="a.ogg" ext="ogg" />));
  const video = host.querySelector("video")!;
  expect(video.className).toBe("media-el");
  Object.defineProperty(video, "videoWidth", { value: 0 });
  Object.defineProperty(video, "videoHeight", { value: 0 });
  act(() => { video.dispatchEvent(new Event("loadedmetadata")); });
  expect(host.querySelector(".audio-player video")).toBe(video);
  expect(host.textContent).toContain("a.ogg");
});

it("distinguishes unreadable, undecodable and unsupported media", () => {
  expect(mediaErrorMessage("a.mp3", "mp3", 2)).toContain("could not read");
  expect(mediaErrorMessage("a.mp3", "mp3", 3)).toContain("could not be decoded");
  expect(mediaErrorMessage("a.opus", "opus", 4)).toContain("cannot play OPUS");
});

it("offers Retry after a media error and mounts a fresh player", () => {
  root = createRoot(host);
  act(() => root.render(<VideoPlayer className="media-el" src="asset://x/clip.mp4" name="clip.mp4" ext="mp4" />));
  const first = host.querySelector("video")!;
  act(() => { first.dispatchEvent(new Event("error")); });
  expect(host.querySelector("video")).toBeNull();
  const retry = [...host.querySelectorAll("button")].find((b) => b.textContent === "Retry");
  expect(retry).toBeDefined();
  act(() => retry!.click());
  const again = host.querySelector("video");
  expect(again).not.toBeNull();
  expect(again).not.toBe(first);
  expect(host.querySelector('[role="alert"]')).toBeNull();

  act(() => root.render(<AudioPlayer src="asset://x/song.mp3" name="song.mp3" ext="mp3" />));
  act(() => { host.querySelector("audio")!.dispatchEvent(new Event("error")); });
  act(() => [...host.querySelectorAll("button")].find((b) => b.textContent === "Retry")!.click());
  expect(host.querySelector("audio")).not.toBeNull();
});
