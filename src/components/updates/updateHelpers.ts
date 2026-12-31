import { checkUpdateChannel } from "../../services/updateService";
import type { UpdateChannel } from "../../types";

export interface UpdateChannelMetadata {
  version: string;
  body?: string;
  channel: UpdateChannel;
}

/** Checks a channel and immediately releases the underlying native update handle. */
export async function checkUpdateChannelMetadata(
  channel: UpdateChannel,
): Promise<UpdateChannelMetadata | null> {
  const update = await checkUpdateChannel(channel);
  try {
    return update
      ? { version: update.version, body: update.body, channel }
      : null;
  } finally {
    await update?.close();
  }
}
