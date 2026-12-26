import type { TransferResult } from '../../domain/nativeWorkspace';

// Labels are relative to the device showing the receipt, including its local sharing history.
const labels = {
  sent: ['已发送', 'Sent'],
  received: ['已接收', 'Received'],
  declined: ['我已拒收', 'Declined by you'],
  peerDeclined: ['对方已拒收', 'Declined by peer'],
  withdrawn: ['我已撤回', 'Withdrawn by you'],
  peerWithdrew: ['发送方已撤回', 'Withdrawn by sender'],
  cancelled: ['我已取消', 'Cancelled by you'],
  peerCancelled: ['对方已取消', 'Cancelled by peer'],
  interrupted: ['传输中断', 'Interrupted'],
  expired: ['已过期', 'Expired'],
  failed: ['传输失败', 'Transfer failed'],
  tooMany: ['超出项数限制', 'Too many items'],
  tooLarge: ['超出大小限制', 'Size limit exceeded'],
  readDenied: ['无读取权限', 'Read access denied'],
  changed: ['文件已变化', 'File changed'],
  unsafe: ['内容不受支持', 'Unsupported selection'],
  unreadable: ['无法读取', 'Could not read'],
  nameConflict: ['名称冲突', 'Name conflict'],
  diskFull: ['磁盘空间不足', 'Disk full'],
} satisfies Record<TransferResult, [string, string]>;

const guidance: Partial<Record<TransferResult, [string, string]>> = {
  tooMany: ['一次最多发送 2048 项，包含文件和子文件夹。请拆分后分批发送。',
    'Select up to 2048 items, including files and subfolders. Split the selection into smaller batches.'],
  tooLarge: ['文件或文件夹超过 1 TiB，请拆分后分批发送。', 'The selection exceeds 1 TiB. Send smaller batches.'],
  readDenied: ['请检查文件或文件夹的访问权限。', 'Check your permission to read the file or folder.'],
  changed: ['文件已更改、移动或删除，请重新选择。', 'The file changed, moved or was deleted. Select it again.'],
  unsafe: ['请检查文件名、链接或图片大小。', 'Check the names, links and image size.'],
  unreadable: ['请检查文件、文件夹或剪贴板后重新选择。', 'Check the files, folders or clipboard, then select again.'],
  nameConflict: ['已有同名文件或文件夹，未覆盖。请选择其他文件夹。', 'A file or folder with this name already exists. Nothing was overwritten. Choose another folder.'],
  diskFull: ['请腾出空间或选择其他磁盘。', 'Free up space or choose another drive.'],
};

export function transferLabel(result: TransferResult, zh: boolean) {
  return labels[result][zh ? 0 : 1];
}

export function transferHint(result: TransferResult, zh: boolean) {
  return guidance[result]?.[zh ? 0 : 1];
}
