"""A Qt 6 window for dev/try-exchange.py. What it got is its title."""

import sys

from PyQt6.QtCore import QMimeData, Qt
from PyQt6.QtGui import QDrag, QKeySequence
from PyQt6.QtWidgets import QApplication, QWidget

NAME = sys.argv[1]


def words():
    data = QMimeData()
    data.setText(f"from {NAME}")
    return data


class Window(QWidget):
    def __init__(self):
        super().__init__()
        self.setWindowTitle(NAME)
        self.setAcceptDrops(True)
        self.resize(600, 400)

    def say(self, text):
        self.setWindowTitle(text)

    def mouseMoveEvent(self, event):
        if event.buttons() & Qt.MouseButton.LeftButton:
            drag = QDrag(self)
            drag.setMimeData(words())
            done = drag.exec(Qt.DropAction.CopyAction | Qt.DropAction.MoveAction)
            print("drag ended", done, flush=True)

    def dragEnterEvent(self, event):
        event.acceptProposedAction()

    def dropEvent(self, event):
        self.say(f"{NAME} dropped: {event.mimeData().text()}")
        event.acceptProposedAction()

    def keyPressEvent(self, event):
        if event.matches(QKeySequence.StandardKey.Copy):
            QApplication.clipboard().setMimeData(words())
        elif event.matches(QKeySequence.StandardKey.Paste):
            self.say(f"{NAME} pasted: {QApplication.clipboard().text()}")


app = QApplication([])
app.setDesktopFileName(NAME)
window = Window()
window.show()
app.exec()
