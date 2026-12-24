// A person's picture: one fetch per version for every place that draws it, the stand-in when it
// does not load, and a refusal said in words.

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import "../i18n";
import { ApiError } from "../api/types";

vi.mock("../api/PondApiClient", () => ({
  api: { getProfilePicture: vi.fn(), setProfilePicture: vi.fn(), removeProfilePicture: vi.fn() },
}));
vi.mock("../lib/imageAttach", () => ({ prepareImage: vi.fn(async () => ({ data: "c21hbGw=" })) }));

import { api } from "../api/PondApiClient";
import { MemberPicture, MemberPictureButtons } from "./MemberPicture";

const settle = () => act(async () => {});

beforeEach(() => {
  vi.clearAllMocks();
  vi.spyOn(console, "warn").mockImplementation(() => {});
  let made = 0;
  vi.spyOn(URL, "createObjectURL").mockImplementation(() => `blob:${(made += 1)}`);
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("a person's picture", () => {
  it("is fetched once for two places, and again for a new version", async () => {
    vi.mocked(api.getProfilePicture).mockResolvedValue(new Blob(["x"]));
    const both = (picture: string) => (
      <>
        <MemberPicture member={{ id: "ada", picture }}>A</MemberPicture>
        <MemberPicture member={{ id: "ada", picture }}>A</MemberPicture>
      </>
    );
    const { container, rerender } = render(both("v1"));
    await settle();
    expect(container.querySelectorAll("img")).toHaveLength(2);
    expect(api.getProfilePicture).toHaveBeenCalledTimes(1);

    rerender(both("v2"));
    await settle();
    expect(api.getProfilePicture).toHaveBeenCalledTimes(2);
    expect(container.querySelector("img")?.getAttribute("src")).toBe("blob:2");
  });

  it("leaves the letter when there is none, or it does not load, and asks again later", async () => {
    vi.mocked(api.getProfilePicture).mockRejectedValue(new Error("offline"));
    render(<MemberPicture member={{ id: "ben", picture: null }}>B</MemberPicture>);
    await settle();
    expect(api.getProfilePicture).not.toHaveBeenCalled();
    cleanup();

    const drawn = () => render(<MemberPicture member={{ id: "ben", picture: "v1" }}>B</MemberPicture>);
    drawn();
    await settle();
    expect(screen.getByText("B")).toBeTruthy();
    cleanup();
    drawn();
    await settle();
    expect(api.getProfilePicture).toHaveBeenCalledTimes(2);
  });
});

describe("a picture that did not load", () => {
  it("is asked for again while the screen stays up", async () => {
    vi.useFakeTimers();
    try {
      vi.mocked(api.getProfilePicture).mockRejectedValueOnce(new Error("offline")).mockResolvedValue(new Blob(["x"]));
      const { container } = render(<MemberPicture member={{ id: "dee", picture: "v1" }}>D</MemberPicture>);
      await settle();
      expect(container.querySelector("img")).toBeNull();
      await act(() => vi.advanceTimersByTimeAsync(30_000));
      expect(container.querySelector("img")).not.toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("changing it", () => {
  const cy = { id: "cy", display_name: "Cy", picture: null };

  it("sends the shrunk picture and passes on its version", async () => {
    vi.mocked(api.setProfilePicture).mockResolvedValue({ picture: "v9" });
    const onChanged = vi.fn();
    render(<MemberPictureButtons member={cy} onChanged={onChanged} />);
    expect(screen.queryByText("Remove picture")).toBeNull();

    const file = new File(["x"], "me.png", { type: "image/png" });
    fireEvent.change(screen.getByLabelText("Choose a picture for Cy"), { target: { files: [file] } });
    await settle();
    expect(api.setProfilePicture).toHaveBeenCalledWith("cy", "c21hbGw=");
    expect(onChanged).toHaveBeenCalledWith("v9");
  });

  it("is not offered by a Pond that keeps no pictures", () => {
    const { container } = render(<MemberPictureButtons member={{ ...cy, picture: undefined }} onChanged={() => {}} />);
    expect(container.innerHTML).toBe("");
  });

  it("says who may change it when the Pond refuses", async () => {
    vi.mocked(api.removeProfilePicture).mockRejectedValue(new ApiError(403, "no"));
    const onChanged = vi.fn();
    render(<MemberPictureButtons member={{ ...cy, picture: "v1" }} onChanged={onChanged} />);
    fireEvent.click(screen.getByRole("button", { name: "Remove the picture for Cy" }));
    await settle();
    expect(screen.getByRole("alert").textContent).toMatch(/household's owner/);
    expect(onChanged).not.toHaveBeenCalled();
  });
});
