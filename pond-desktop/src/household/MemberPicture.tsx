// A person's picture where a screen draws them, and the buttons that change it.

import { useRef, useState, type ReactNode } from "react";
import { Button } from "@heroui/react";
import { useTranslation } from "react-i18next";
import { api } from "../api/PondApiClient";
import { ApiError, type HouseholdProfile } from "../api/types";
import { prepareImage } from "../lib/imageAttach";
import { useMemberPicture } from "./memberPictures";
import "./member-picture.css";

type Pictured = Pick<HouseholdProfile, "id" | "picture">;

/** Fills the circle it is put in; `children`, the letter or emoji, stands in without a picture. */
export function MemberPicture({ member, children }: { member: Pictured | null; children: ReactNode }) {
  const url = useMemberPicture(member?.id ?? "", member?.picture);
  // The name is always written beside it or on its frame, so it is not read out twice.
  return url ? <img className="member-picture" src={url} alt="" draggable={false} /> : <>{children}</>;
}

/** Adds, changes and removes one person's picture. */
export function MemberPictureButtons({
  member,
  onChanged,
}: {
  member: Pick<HouseholdProfile, "id" | "picture" | "display_name">;
  onChanged: (picture: string | null) => void;
}) {
  const { t } = useTranslation();
  const chooser = useRef<HTMLInputElement>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const name = member.display_name;
  // A Pond that keeps no pictures leaves the field out.
  if (member.picture === undefined) return null;

  async function change(work: () => Promise<{ picture: string | null }>) {
    setBusy(true);
    setError(null);
    try {
      onChanged((await work()).picture);
    } catch (e) {
      console.warn("[household] a profile picture was not changed", e);
      setError(t(e instanceof ApiError && e.status === 403 ? "memberPicture.notYours" : "memberPicture.failed"));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="member-picture-buttons">
      <input
        ref={chooser}
        type="file"
        accept="image/jpeg,image/png,image/webp"
        hidden
        aria-label={t("memberPicture.choose", { name })}
        onChange={(e) => {
          const file = e.target.files?.[0];
          // Cleared, so choosing the same file again is still a choice.
          e.target.value = "";
          if (file) void change(async () => api.setProfilePicture(member.id, (await prepareImage(file)).data));
        }}
      />
      <Button
        size="sm"
        variant="secondary"
        isDisabled={busy}
        aria-label={t(member.picture ? "memberPicture.changeFor" : "memberPicture.addFor", { name })}
        onPress={() => chooser.current?.click()}
      >
        {t(busy ? "memberPicture.saving" : member.picture ? "memberPicture.change" : "memberPicture.add")}
      </Button>
      {member.picture && (
        <Button
          size="sm"
          variant="secondary"
          isDisabled={busy}
          aria-label={t("memberPicture.removeFor", { name })}
          onPress={() => void change(() => api.removeProfilePicture(member.id))}
        >
          {t("memberPicture.remove")}
        </Button>
      )}
      {error && (
        <p className="member-picture-buttons__error" role="alert">
          {error}
        </p>
      )}
    </div>
  );
}
