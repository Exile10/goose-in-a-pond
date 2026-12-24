import { useEffect, useRef } from "react";
import { useTranslation } from "react-i18next";
import { ArrowLeft } from "lucide-react";
import { LongTaskCard } from "../../longtasks/LongTaskCard";
import { useLongTasks } from "../../longtasks/useLongTasks";

interface Props {
  taskId: string;
  variant: "classic" | "hub";
  onBack: () => void;
}

/**
 * The task a notice reports on, in place of the list: a task started outside a conversation (one of
 * the member's agents) has no chat to open, so its result is read here.
 */
export function NoticeTask({ taskId, variant, onBack }: Props) {
  const { t } = useTranslation();
  const longTasks = useLongTasks(null, [taskId]);
  const backRef = useRef<HTMLButtonElement>(null);

  // The row that was pressed is gone, so focus would otherwise fall to the document.
  useEffect(() => backRef.current?.focus(), []);

  return (
    <div className="nfeed">
      <button ref={backRef} type="button" className="nfeed__back" onClick={onBack}>
        <ArrowLeft size={16} aria-hidden="true" />
        {t("notifications.backToList")}
      </button>
      <LongTaskCard id={taskId} longTasks={longTasks} variant={variant} openResult />
    </div>
  );
}
