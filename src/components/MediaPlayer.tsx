import { useState, type SyntheticEvent } from "react";

/** Plain-language reason for a media element error. */
export function mediaErrorMessage(name: string, ext: string, code: number | undefined): string {
  const format = ext ? ext.toUpperCase() : "this";
  if (code === 2) return `Mesa could not read ${name}. The file may be unavailable or still being written.`;
  if (code === 3) return `${name} could not be decoded. It may be damaged or use a codec this system cannot play.`;
  return `This system's media player cannot play ${format} files like ${name}. The file is unchanged; open it in another app.`;
}

/** The failure reason and a Retry that mounts a fresh media element (`attempt` is its key). */
function useMediaError(name: string, ext: string) {
  const [error, setError] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  const onError = (event: SyntheticEvent<HTMLMediaElement>) => setError(mediaErrorMessage(name, ext, event.currentTarget.error?.code));
  const notice = error && (
    <div className="media-player-error" role="alert">
      <span>{error}</span>
      <button type="button" className="btn" onClick={() => { setError(null); setAttempt((n) => n + 1); }}>Retry</button>
    </div>
  );
  return { notice, attempt, onError };
}

/** Audio player that says when the system cannot play the file. */
export function AudioPlayer({ src, name, ext }: { src: string; name: string; ext: string }) {
  const { notice, attempt, onError } = useMediaError(name, ext);
  if (notice) return notice;
  return (
    <figure className="audio-player">
      <figcaption className="media-name">{name}</figcaption>
      <audio key={attempt} src={src} controls preload="metadata" onError={onError} />
    </figure>
  );
}

/** Video player; a file with no picture (audio-only Ogg) gets the compact audio layout. */
export function VideoPlayer({ src, name, ext, className }: { src: string; name: string; ext: string; className: string }) {
  const { notice, attempt, onError } = useMediaError(name, ext);
  const [audioOnly, setAudioOnly] = useState(false);
  if (notice) return notice;
  // One stable <video> position, so switching layout never reloads the media.
  return (
    <div className={audioOnly ? "audio-player" : "video-player"}>
      {audioOnly && <div className="media-name">{name}</div>}
      <video
        key={attempt}
        className={audioOnly ? undefined : className}
        src={src}
        controls
        preload="metadata"
        onError={onError}
        onLoadedMetadata={(e) => setAudioOnly(e.currentTarget.videoWidth === 0 && e.currentTarget.videoHeight === 0)}
      />
    </div>
  );
}
