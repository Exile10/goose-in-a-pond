/** Copies text, resolving to whether it worked. */
export async function copyText(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    // No clipboard API: the dashboard over plain HTTP on the home network. The old command still works there.
    const field = document.createElement("textarea");
    field.value = text;
    field.style.position = "fixed";
    field.style.opacity = "0";
    document.body.appendChild(field);
    field.select();
    try {
      return document.execCommand("copy");
    } catch (e) {
      console.warn("[copyText] this browser refused to copy:", e);
      return false;
    } finally {
      field.remove();
    }
  }
}
